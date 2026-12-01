//! Page bytes and cover thumbnails. Pages are sent exactly as stored (full quality); PDFs are rendered once and cached.
use crate::formats::{self, Format};
use crate::state::{AppState, ZipHandle};
use anyhow::{anyhow, bail, Context, Result};
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct VolumeRef {
    pub id: i64,
    pub path: PathBuf,
    pub format: Format,
    pub pages: Vec<String>,
    pub mtime: i64,
}

pub async fn volume(st: &Arc<AppState>, id: i64) -> Result<Option<VolumeRef>> {
    st.db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT v.path, v.format, v.pages, v.mtime FROM volumes v JOIN series s ON s.id = v.series_id WHERE v.id = ?1 AND v.deleted = 0",
                [id],
                |r| {
                    Ok(VolumeRef {
                        id,
                        path: PathBuf::from(r.get::<_, String>(0)?),
                        format: Format::parse(&r.get::<_, String>(1)?).unwrap_or(Format::Zip),
                        pages: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                        mtime: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
        .await
}

fn zip_handle(st: &AppState, v: &VolumeRef) -> Result<ZipHandle> {
    if let Some(h) = st.zips.lock().get(&v.id) {
        return Ok(h.clone());
    }
    let z = zip::ZipArchive::new(BufReader::new(File::open(&v.path)?)).context("opening archive")?;
    let h = Arc::new(Mutex::new(z));
    st.zips.lock().put(v.id, h.clone());
    Ok(h)
}

fn extract_dir(st: &AppState, v: &VolumeRef) -> PathBuf {
    st.paths.extract().join(format!("{}-{}", v.id, v.mtime))
}

/// Returns the bytes and content type of page `index` (0-based).
pub async fn page(st: &Arc<AppState>, v: &VolumeRef, index: usize) -> Result<(Vec<u8>, &'static str)> {
    let name = v.pages.get(index).ok_or_else(|| anyhow!("no page {index}"))?.clone();
    match v.format {
        Format::Folder => {
            let p = v.path.join(name.replace('/', "\\"));
            Ok((tokio::fs::read(&p).await?, formats::mime_for(&name)))
        }
        Format::Zip | Format::Epub => {
            let st2 = st.clone();
            let v2 = v.clone();
            let n2 = name.clone();
            let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
                let h = zip_handle(&st2, &v2)?;
                let mut z = h.lock();
                formats::zip_read(&mut z, &n2)
            })
            .await??;
            Ok((bytes, formats::mime_for(&name)))
        }
        Format::Rar | Format::SevenZ => {
            let dir = extract_dir(st, v);
            if !dir.is_dir() {
                let lock = st.extracting.lock().entry(v.id).or_default().clone();
                let _g = lock.lock().await;
                if !dir.is_dir() {
                    let (path, fmt, d) = (v.path.clone(), v.format, dir.clone());
                    tokio::task::spawn_blocking(move || formats::extract_all(&path, fmt, &d)).await??;
                }
            }
            let p = dir.join(name.replace('/', "\\"));
            Ok((tokio::fs::read(&p).await.with_context(|| format!("reading {}", p.display()))?, formats::mime_for(&name)))
        }
        Format::Pdf => {
            let cache = st.paths.pdf().join(format!("{}-{}", v.id, v.mtime)).join(format!("{index:04}.jpg"));
            if let Ok(b) = tokio::fs::read(&cache).await {
                return Ok((b, "image/jpeg"));
            }
            let path = v.path.clone();
            let bytes = tokio::task::spawn_blocking(move || crate::pdf::render(&path, index)).await??;
            if let Some(parent) = cache.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            let _ = tokio::fs::write(&cache, &bytes).await;
            Ok((bytes, "image/jpeg"))
        }
    }
}

pub fn cover_path(st: &AppState, volume_id: i64, mtime: i64) -> PathBuf {
    st.paths.covers().join(format!("{volume_id}-{mtime}.jpg"))
}

/// A 480 px wide JPEG of the first page, made once and kept on disk.
pub async fn cover(st: &Arc<AppState>, v: &VolumeRef) -> Result<PathBuf> {
    let out = cover_path(st, v.id, v.mtime);
    if out.exists() {
        return Ok(out);
    }
    if v.pages.is_empty() {
        bail!("no pages");
    }
    let (bytes, _) = page(st, v, 0).await?;
    let out2 = out.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let img = image::load_from_memory(&bytes)?;
        let thumb = img.thumbnail(480, 720).to_rgb8();
        let mut buf = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 85).encode_image(&thumb)?;
        let tmp = out2.with_extension("tmp");
        std::fs::write(&tmp, &buf)?;
        std::fs::rename(&tmp, &out2)?;
        Ok(())
    })
    .await??;
    Ok(out)
}

/// Makes covers for every volume in the background after a scan, so the library opens instantly.
pub async fn warm_covers(st: Arc<AppState>) {
    let ids: Vec<(i64, i64)> = st
        .db
        .read(|c| {
            let mut q = c.prepare("SELECT id, mtime FROM volumes WHERE deleted = 0 AND error IS NULL AND page_count > 0")?;
            let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(|r| r.ok()).collect();
            Ok(r)
        })
        .await
        .unwrap_or_default();
    for (id, mtime) in ids {
        if cover_path(&st, id, mtime).exists() {
            continue;
        }
        if let Ok(Some(v)) = volume(&st, id).await {
            if let Err(e) = cover(&st, &v).await {
                tracing::debug!("cover for volume {id}: {e:#}");
            }
        }
    }
}

/// Removes extracted RAR/7z folders and rendered PDF pages nobody has opened for a week.
pub fn prune_cache(st: &AppState) {
    let week = std::time::Duration::from_secs(7 * 86400);
    for dir in [st.paths.extract(), st.paths.pdf()] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.filter_map(|e| e.ok()) {
                let old = e.metadata().and_then(|m| m.accessed().or_else(|_| m.modified())).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > week);
                if old {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
    }
}

pub fn is_inside(root: &Path, p: &Path) -> bool {
    let (Ok(r), Ok(c)) = (root.canonicalize(), p.canonicalize()) else { return false };
    c.starts_with(r)
}
