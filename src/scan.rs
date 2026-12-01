//! Reads the book folder: root → libraries → series folders → volumes. Never writes to it.
use crate::db::{next_seq, now_ms};
use crate::formats::{self, Format};
use crate::state::{AppState, Event};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

struct Candidate {
    library: String,
    series_folder: PathBuf,
    path: PathBuf,
}

struct Warning {
    path: String,
    kind: &'static str,
    title: String,
    detail: String,
}

fn skip_name(name: &str) -> bool {
    name.starts_with('.') || name.starts_with('$') || name.eq_ignore_ascii_case("System Volume Information") || name.starts_with("__MACOSX")
}

fn mtime(p: &Path) -> i64 {
    std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn sorted_dir(p: &Path) -> Vec<std::fs::DirEntry> {
    let mut v: Vec<_> = std::fs::read_dir(p).map(|r| r.filter_map(|e| e.ok()).collect()).unwrap_or_default();
    v.sort_by(|a, b| formats::natural_cmp(&a.file_name().to_string_lossy(), &b.file_name().to_string_lossy()));
    v
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).to_string_lossy().replace('\\', " › ")
}

/// A folder volume's signature: total size and newest change of its images.
fn folder_signature(p: &Path) -> (i64, i64) {
    let mut size = 0i64;
    let mut newest = mtime(p);
    for e in walkdir::WalkDir::new(p).min_depth(1).max_depth(4).into_iter().filter_map(|e| e.ok()) {
        if let Ok(m) = e.metadata() {
            if m.is_file() {
                size += m.len() as i64;
            }
            if let Some(t) = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
                newest = newest.max(t.as_secs() as i64);
            }
        }
    }
    (size, newest)
}

fn has_images(p: &Path) -> bool {
    walkdir::WalkDir::new(p).min_depth(1).max_depth(3).into_iter().filter_map(|e| e.ok()).any(|e| e.file_type().is_file() && formats::is_image_name(&e.file_name().to_string_lossy()))
}

/// Finds every volume under the root and collects folder-shape warnings.
fn discover(root: &Path, warnings: &mut Vec<Warning>) -> (Vec<String>, Vec<Candidate>) {
    let mut libs = Vec::new();
    let mut out = Vec::new();
    for lib in sorted_dir(root) {
        let lname = lib.file_name().to_string_lossy().to_string();
        if skip_name(&lname) {
            continue;
        }
        let lpath = lib.path();
        if !lpath.is_dir() {
            if formats::is_volume_file(&lpath) || formats::is_image_name(&lname) {
                warnings.push(Warning {
                    path: lpath.to_string_lossy().into(),
                    kind: "layout",
                    title: format!("{lname} sits directly in the book folder"),
                    detail: "It isn’t imported. Put it in a library folder and a series folder, such as Manga › Series › Volume 01.".into(),
                });
            }
            continue;
        }
        libs.push(lname.clone());
        let mut loose_in_lib = 0;
        for series in sorted_dir(&lpath) {
            let sname = series.file_name().to_string_lossy().to_string();
            if skip_name(&sname) {
                continue;
            }
            let spath = series.path();
            if !spath.is_dir() {
                if formats::is_volume_file(&spath) || formats::is_image_name(&sname) {
                    loose_in_lib += 1;
                }
                continue;
            }
            let mut loose_images = 0;
            for v in sorted_dir(&spath) {
                let vname = v.file_name().to_string_lossy().to_string();
                if skip_name(&vname) {
                    continue;
                }
                let vpath = v.path();
                if vpath.is_dir() {
                    if has_images(&vpath) {
                        out.push(Candidate { library: lname.clone(), series_folder: spath.clone(), path: vpath });
                    }
                } else if formats::is_volume_file(&vpath) {
                    out.push(Candidate { library: lname.clone(), series_folder: spath.clone(), path: vpath });
                } else if formats::is_image_name(&vname) {
                    loose_images += 1;
                }
            }
            if loose_images > 0 {
                warnings.push(Warning {
                    path: spath.to_string_lossy().into(),
                    kind: "loose_images",
                    title: format!("{loose_images} image{} sit directly in {}", if loose_images == 1 { "" } else { "s" }, rel(root, &spath)),
                    detail: "They aren’t imported. Move them into a volume folder, such as “Volume 05”.".into(),
                });
            }
        }
        if loose_in_lib > 0 {
            warnings.push(Warning {
                path: lpath.to_string_lossy().into(),
                kind: "layout",
                title: format!("{loose_in_lib} file{} sit directly in {lname}", if loose_in_lib == 1 { "" } else { "s" }),
                detail: "They aren’t imported. Put each series in its own folder inside the library.".into(),
            });
        }
    }
    (libs, out)
}

struct Existing {
    id: i64,
    size: i64,
    mtime: i64,
    deleted: bool,
    error: bool,
}

/// One pass over the whole book folder. Unchanged volumes are skipped by size and date, so re-scans are quick.
pub fn scan_all(st: &Arc<AppState>) -> Result<bool> {
    let started = Instant::now();
    let root = st.root();
    let mut warnings = Vec::new();
    if !root.is_dir() {
        warnings.push(Warning {
            path: root.to_string_lossy().into(),
            kind: "layout",
            title: format!("The book folder {} can’t be found", root.display()),
            detail: "Check the drive is connected, or choose another folder.".into(),
        });
        save_warnings(st, &warnings)?;
        return Ok(false);
    }
    let (libs, candidates) = discover(&root, &mut warnings);
    {
        let mut s = st.scan.lock();
        s.running = true;
        s.done = 0;
        s.total = candidates.len();
        s.per_library.clear();
        for c in &candidates {
            s.per_library.entry(c.library.clone()).or_insert((0, 0)).1 += 1;
        }
    }
    st.emit(Event::Scan { running: true, done: 0, total: candidates.len() });

    let existing: HashMap<String, Existing> = st.db.read_sync(|c| {
        let mut q = c.prepare("SELECT path, id, size, mtime, deleted, error IS NOT NULL FROM volumes")?;
        let rows = q.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, Existing { id: r.get(1)?, size: r.get(2)?, mtime: r.get(3)?, deleted: r.get::<_, i64>(4)? != 0, error: r.get(5)? }))
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    })?;

    let mut changed = false;
    let mut seen_paths = HashSet::new();
    let mut seen_series = HashSet::new();
    let lib_ids = ensure_libraries(st, &libs, &mut changed)?;

    // group by series so each series is written in one transaction
    let mut by_series: Vec<(PathBuf, String, Vec<PathBuf>)> = Vec::new();
    for c in candidates {
        match by_series.last_mut() {
            Some((f, _, v)) if *f == c.series_folder => v.push(c.path),
            _ => by_series.push((c.series_folder, c.library, vec![c.path])),
        }
    }

    for (folder, lib, vols) in by_series {
        let folder_s = folder.to_string_lossy().to_string();
        seen_series.insert(folder_s.clone());
        let series_name = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let lib_id = lib_ids[&lib];
        struct Indexed {
            path: String,
            name: String,
            fmt: Format,
            pages: Vec<String>,
            size: i64,
            mtime: i64,
            number: Option<f64>,
            issue: Option<(i64, i64)>,
            title: Option<String>,
            comic_series: Option<String>,
            error: Option<String>,
        }
        let mut work = Vec::new();
        let mut revive = Vec::new();
        for path in &vols {
            let ps = path.to_string_lossy().to_string();
            seen_paths.insert(ps.clone());
            let is_dir = path.is_dir();
            let (size, mt) = if is_dir {
                folder_signature(path)
            } else {
                (std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0), mtime(path))
            };
            if let Some(e) = existing.get(&ps) {
                if e.size == size && e.mtime == mt && !e.error {
                    if e.deleted {
                        revive.push(e.id);
                    }
                    bump(st, &lib);
                    continue;
                }
            }
            let name = if is_dir {
                path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
            } else {
                path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
            };
            let mut item = Indexed {
                path: ps.clone(),
                name: name.clone(),
                fmt: Format::Folder,
                pages: vec![],
                size,
                mtime: mt,
                number: None,
                issue: None,
                title: None,
                comic_series: None,
                error: None,
            };
            let info = formats::parse_name(&name, &series_name);
            item.number = info.number;
            item.issue = info.issue;
            match formats::detect(path).and_then(|f| formats::list(path, f).map(|l| (f, l))) {
                Ok((fmt, listing)) => {
                    item.fmt = fmt;
                    if listing.pages.is_empty() {
                        item.error = Some("No page images inside".into());
                    }
                    item.pages = listing.pages;
                    if let Some(ci) = listing.comic_info {
                        if let Some(n) = ci.volume.as_deref().or(ci.number.as_deref()).and_then(|n| n.trim().parse::<f64>().ok()) {
                            if item.issue.is_none() {
                                item.number = Some(n);
                            }
                        }
                        item.title = ci.title;
                        item.comic_series = ci.series;
                    }
                }
                Err(e) => {
                    item.fmt = formats::detect(path).unwrap_or(Format::Zip);
                    item.error = Some(e.to_string());
                }
            }
            if let Some(err) = &item.error {
                warnings.push(Warning {
                    path: ps.clone(),
                    kind: "damaged",
                    title: format!("{} can’t be opened", rel(&root, path)),
                    detail: format!("{err}. Replace the file and it’s picked up automatically."),
                });
            }
            work.push(item);
            bump(st, &lib);
        }
        let any_new = !work.is_empty() || !revive.is_empty();
        let series_known = st.db.read_sync(|c| {
            Ok(c.query_row("SELECT id, deleted, deleted_from_app FROM series WHERE folder = ?1", [&folder_s], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)? != 0))
            })
            .optional()?)
        })?;
        if !any_new && matches!(series_known, Some((_, false, _))) {
            continue;
        }
        changed = true;
        st.db.write_sync(|tx| {
            let seq = next_seq(tx)?;
            let now = now_ms();
            let series_id = match series_known {
                Some((id, deleted, _)) => {
                    if deleted || any_new {
                        tx.execute("UPDATE series SET deleted = 0, deleted_from_app = 0, library_id = ?2, updated = ?3, seq = ?4 WHERE id = ?1", params![id, lib_id, now, seq])?;
                    }
                    id
                }
                None => {
                    tx.execute(
                        "INSERT INTO series(library_id, folder, name, added, updated, seq) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                        params![lib_id, folder_s, series_name, now, seq],
                    )?;
                    tx.last_insert_rowid()
                }
            };
            for id in &revive {
                tx.execute("UPDATE volumes SET deleted = 0, seq = ?2 WHERE id = ?1", params![id, seq])?;
            }
            for w in &work {
                let pages = serde_json::to_string(&w.pages)?;
                tx.execute(
                    "INSERT INTO volumes(series_id, path, name, format, number, issue_year, issue_number, title, pages, page_count, size, mtime, added, deleted, error, seq)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, ?14, ?15)
                     ON CONFLICT(path) DO UPDATE SET series_id = ?1, name = ?3, format = ?4, number = ?5, issue_year = ?6, issue_number = ?7, title = ?8,
                       pages = ?9, page_count = ?10, size = ?11, mtime = ?12, deleted = 0, error = ?14, seq = ?15",
                    params![
                        series_id,
                        w.path,
                        w.name,
                        w.fmt.as_str(),
                        w.number,
                        w.issue.map(|i| i.0),
                        w.issue.map(|i| i.1),
                        w.title,
                        pages,
                        w.pages.len() as i64,
                        w.size,
                        w.mtime,
                        now,
                        w.error,
                        seq
                    ],
                )?;
                if let Some(cs) = &w.comic_series {
                    tx.execute("UPDATE series SET comic_series = ?2 WHERE id = ?1 AND comic_series IS NULL", params![series_id, cs])?;
                }
            }
            // a series is a magazine when every volume is an issue ("2026 Issue 52")
            let (total, issues): (i64, i64) = tx.query_row(
                "SELECT COUNT(*), COUNT(issue_year) FROM volumes WHERE series_id = ?1 AND deleted = 0",
                [series_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let kind = if total > 0 && total == issues { "magazine" } else { "manga" };
            tx.execute("UPDATE series SET kind = ?2, seq = ?3 WHERE id = ?1 AND kind != ?2", params![series_id, kind, seq])?;
            Ok(())
        })?;
    }

    // whatever wasn't seen has gone from the folder
    let gone: Vec<i64> = existing.iter().filter(|(p, e)| !e.deleted && !seen_paths.contains(*p)).map(|(_, e)| e.id).collect();
    let live_series: Vec<(i64, String)> = st.db.read_sync(|c| {
        let mut q = c.prepare("SELECT id, folder FROM series WHERE deleted = 0")?;
        let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(|r| r.ok()).collect();
        Ok(r)
    })?;
    let gone_series: Vec<i64> = live_series.into_iter().filter(|(_, f)| !seen_series.contains(f)).map(|(id, _)| id).collect();
    if !gone.is_empty() || !gone_series.is_empty() {
        changed = true;
        st.db.write_sync(|tx| {
            let seq = next_seq(tx)?;
            for id in &gone {
                tx.execute("UPDATE volumes SET deleted = 1, seq = ?2 WHERE id = ?1", params![id, seq])?;
            }
            for id in &gone_series {
                tx.execute("UPDATE series SET deleted = 1, seq = ?2 WHERE id = ?1", params![id, seq])?;
            }
            Ok(())
        })?;
    }

    save_warnings(st, &warnings)?;
    let elapsed = started.elapsed().as_millis() as i64;
    let seq = st.db.read_sync(crate::db::current_seq)?;
    {
        let mut s = st.scan.lock();
        s.running = false;
        s.done = s.total;
        s.last_finished = Some(now_ms());
        s.last_duration_ms = Some(elapsed);
    }
    st.emit(Event::Scan { running: false, done: 0, total: 0 });
    if changed {
        st.emit(Event::Library { seq });
        st.anilist_now.notify_one();
    }
    tracing::info!("scan finished in {elapsed} ms, changed: {changed}");
    Ok(changed)
}

fn bump(st: &AppState, lib: &str) {
    let (done, total) = {
        let mut s = st.scan.lock();
        s.done += 1;
        s.library = lib.to_string();
        if let Some(e) = s.per_library.get_mut(lib) {
            e.0 += 1;
        }
        (s.done, s.total)
    };
    if done % 25 == 0 {
        st.emit(Event::Scan { running: true, done, total });
    }
}

fn ensure_libraries(st: &AppState, libs: &[String], changed: &mut bool) -> Result<HashMap<String, i64>> {
    let root = st.root();
    let known: HashMap<String, (i64, bool)> = st.db.read_sync(|c| {
        let mut q = c.prepare("SELECT name, id, deleted FROM libraries")?;
        let r = q.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get::<_, i64>(2)? != 0))))?.filter_map(|r| r.ok()).collect();
        Ok(r)
    })?;
    let need = libs.iter().any(|l| !matches!(known.get(l), Some((_, false)))) || known.iter().any(|(n, (_, d))| !d && !libs.contains(n));
    if need {
        *changed = true;
        st.db.write_sync(|tx| {
            let seq = next_seq(tx)?;
            for l in libs {
                let path = root.join(l).to_string_lossy().to_string();
                tx.execute(
                    "INSERT INTO libraries(name, path, seq) VALUES (?1, ?2, ?3) ON CONFLICT(name) DO UPDATE SET deleted = 0, path = ?2, seq = ?3",
                    params![l, path, seq],
                )?;
            }
            for (n, (id, d)) in &known {
                if !d && !libs.contains(n) {
                    tx.execute("UPDATE libraries SET deleted = 1, seq = ?2 WHERE id = ?1", params![id, seq])?;
                }
            }
            Ok(())
        })?;
    }
    st.db.read_sync(|c| {
        let mut q = c.prepare("SELECT name, id FROM libraries")?;
        let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(|r| r.ok()).collect();
        Ok(r)
    })
}

fn save_warnings(st: &AppState, w: &[Warning]) -> Result<()> {
    st.db.write_sync(|tx| {
        tx.execute("DELETE FROM warnings WHERE kind IN ('layout', 'loose_images', 'damaged')", [])?;
        for x in w {
            tx.execute(
                "INSERT OR REPLACE INTO warnings(path, kind, title, detail, created) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![x.path, x.kind, x.title, x.detail, now_ms()],
            )?;
        }
        Ok(())
    })
}

/// Scans once at start, then whenever the folder watcher or the status page asks, and every 6 hours.
pub async fn run(st: Arc<AppState>) {
    loop {
        let s = st.clone();
        match tokio::task::spawn_blocking(move || scan_all(&s)).await {
            Ok(Err(e)) => tracing::error!("scan failed: {e:#}"),
            Err(e) => tracing::error!("scan crashed: {e}"),
            _ => {}
        }
        let s = st.clone();
        tokio::spawn(async move { crate::media::warm_covers(s).await });
        tokio::select! {
            _ = st.scan_now.notified() => {}
            _ = tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)) => {}
        }
        // let a burst of file changes settle
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}
