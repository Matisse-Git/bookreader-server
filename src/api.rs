//! The API the iPhone and iPad apps use. JSON in camelCase; every change carries a sequence number.
use crate::auth::{err, random_token, sha256_hex, ApiError, Device};
use crate::db::{current_seq, next_seq, now_ms};
use crate::media;
use crate::state::{AppState, Event};
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::StreamExt;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

type S = State<Arc<AppState>>;
type R<T> = Result<T, ApiError>;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/info", get(info))
        .route("/api/v1/pair", post(pair))
        .route("/api/v1/me", get(me))
        .route("/api/v1/sync", get(sync))
        .route("/api/v1/events", get(events))
        .route("/api/v1/volumes/{id}/pages/{n}", get(page))
        .route("/api/v1/volumes/{id}/cover", get(volume_cover))
        .route("/api/v1/volumes/{id}", axum::routing::patch(edit_volume))
        .route("/api/v1/series/{id}/cover", get(series_cover))
        .route("/api/v1/series/{id}", axum::routing::patch(edit_series))
        .route("/api/v1/series/{id}/state", put(put_series_state))
        .route("/api/v1/series/{id}/hide", post(hide))
        .route("/api/v1/series/{id}/unhide", post(unhide))
        .route("/api/v1/series/{id}/merge", post(merge))
        .route("/api/v1/series/{id}/delete-from-pc", post(delete_from_pc))
        .route("/api/v1/progress/{volume_id}", put(put_progress))
        .route("/api/v1/bookmarks/{id}", put(put_bookmark))
        .route("/api/v1/collections/{id}", put(put_collection))
        .route("/api/v1/sessions", post(post_sessions))
        .route("/api/v1/upload", post(upload))
        .route("/api/v1/anilist", get(crate::anilist::status).post(crate::anilist::connect).delete(crate::anilist::disconnect))
        .route("/api/v1/anilist/search", get(crate::anilist::search))
        .route("/api/v1/anilist/hidden/{media_id}", put(put_anilist_hidden))
}

// ---------- server & pairing ----------

async fn info(State(st): S) -> R<Json<Value>> {
    let cfg = st.cfg.read().clone();
    let has_user = st.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))? > 0)).await?;
    Ok(Json(json!({
        "app": "BookReader Server", "id": cfg.server_id, "name": cfg.name, "version": crate::config::VERSION,
        "ready": has_user, "pdf": crate::pdf::available(), "api": 1
    })))
}

#[derive(Deserialize)]
struct PairReq {
    code: String,
    name: String,
    #[serde(default)]
    kind: String,
}

async fn pair(State(st): S, Json(req): Json<PairReq>) -> R<Json<Value>> {
    let now = now_ms();
    {
        let mut f = st.pair_failures.lock();
        f.retain(|t| now - t < 60_000);
        if f.len() >= 10 {
            return Err(err(StatusCode::TOO_MANY_REQUESTS, "Too many wrong codes. Wait a minute and try again."));
        }
    }
    let ok = st.pairing.lock().as_ref().is_some_and(|p| p.expires > now && p.code == req.code.replace(' ', ""));
    if !ok {
        st.pair_failures.lock().push(now);
        return Err(err(StatusCode::FORBIDDEN, "That code is wrong or has expired. Check the setup page on your PC."));
    }
    let user: Option<(i64, String)> = st.db.read(|c| Ok(c.query_row("SELECT id, name FROM users ORDER BY id LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)).await?;
    let (uid, uname) = user.ok_or_else(|| err(StatusCode::CONFLICT, "Finish setting up the server on your PC first."))?;
    let key = random_token(32);
    let h = sha256_hex(&key);
    let kind = if req.kind.is_empty() { "iPhone".to_string() } else { req.kind.clone() };
    let name = req.name.chars().take(60).collect::<String>();
    let id = st
        .db
        .write(move |tx| {
            tx.execute("INSERT INTO devices(user_id, name, kind, key_hash, created, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?5)", params![uid, name, kind, h, now])?;
            Ok(tx.last_insert_rowid())
        })
        .await?;
    // a code is good for one device
    crate::net::pairing(&st, true);
    let cfg = st.cfg.read().clone();
    Ok(Json(json!({ "key": key, "deviceId": id, "user": { "id": uid, "name": uname },
        "server": { "id": cfg.server_id, "name": cfg.name, "version": crate::config::VERSION } })))
}

async fn me(State(st): S, dev: Device) -> R<Json<Value>> {
    let cfg = st.cfg.read().clone();
    let uid = dev.user_id;
    let uname: String = st.db.read(move |c| Ok(c.query_row("SELECT name FROM users WHERE id = ?1", [uid], |r| r.get(0))?)).await?;
    let a = crate::net::addresses(cfg.port);
    let update = st.update.lock().clone().map(|u| u.version);
    Ok(Json(json!({ "deviceId": dev.id, "deviceName": dev.name, "user": { "id": uid, "name": uname },
        "server": { "id": cfg.server_id, "name": cfg.name, "version": crate::config::VERSION, "updateAvailable": update,
                    "lan": a.lan, "tailscale": a.tailscale.or(a.tailscale_ip), "root": cfg.root.display().to_string() } })))
}

// ---------- sync ----------

#[derive(Deserialize)]
struct SyncQ {
    #[serde(default)]
    since: i64,
}

fn rows(c: &Connection, sql: &str, p: impl rusqlite::Params, f: impl Fn(&rusqlite::Row) -> rusqlite::Result<Value>) -> anyhow::Result<Vec<Value>> {
    let mut q = c.prepare_cached(sql)?;
    let r = q.query_map(p, |r| f(r))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(r)
}

fn json_col(s: Option<String>) -> Value {
    s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

/// Everything that changed after `since` (0 = everything). Apps keep the returned `seq` and ask again on events.
async fn sync(State(st): S, dev: Device, Query(q): Query<SyncQ>) -> R<Json<Value>> {
    let uid = dev.user_id;
    let since = q.since;
    let out = st
        .db
        .read(move |c| {
            let seq = current_seq(c)?;
            let libraries = rows(c, "SELECT id, name, deleted FROM libraries WHERE seq > ?1", [since], |r| {
                Ok(json!({ "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "deleted": r.get::<_, i64>(2)? != 0 }))
            })?;
            let series = rows(
                c,
                "SELECT id, library_id, COALESCE(title_override, comic_series, name), name, kind, hidden, deleted, merged_into,
                        anilist_id, anilist_json, match_state, match_candidates, added, updated, title_override
                 FROM series WHERE seq > ?1",
                [since],
                |r| {
                    let merged: Option<i64> = r.get(7)?;
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?, "libraryId": r.get::<_, i64>(1)?, "title": r.get::<_, String>(2)?,
                        "folderName": r.get::<_, String>(3)?, "kind": r.get::<_, String>(4)?, "hidden": r.get::<_, i64>(5)? != 0,
                        "deleted": r.get::<_, i64>(6)? != 0 || merged.is_some(), "mergedInto": merged,
                        "anilistId": r.get::<_, Option<i64>>(8)?, "anilist": json_col(r.get(9)?), "matchState": r.get::<_, String>(10)?,
                        "candidates": json_col(r.get(11)?), "added": r.get::<_, i64>(12)?, "updated": r.get::<_, i64>(13)?,
                        "titleEdited": r.get::<_, Option<String>>(14)?.is_some()
                    }))
                },
            )?;
            let volumes = rows(
                c,
                "SELECT v.id, COALESCE(s.merged_into, v.series_id), v.name, v.format, COALESCE(v.number_override, v.number), v.issue_year, v.issue_number,
                        v.title, v.page_count, v.size, v.added, v.deleted, v.error, v.mtime
                 FROM volumes v JOIN series s ON s.id = v.series_id WHERE v.seq > ?1",
                [since],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?, "seriesId": r.get::<_, i64>(1)?, "name": r.get::<_, String>(2)?, "format": r.get::<_, String>(3)?,
                        "number": r.get::<_, Option<f64>>(4)?, "issueYear": r.get::<_, Option<i64>>(5)?, "issueNumber": r.get::<_, Option<i64>>(6)?,
                        "title": r.get::<_, Option<String>>(7)?, "pageCount": r.get::<_, i64>(8)?, "size": r.get::<_, i64>(9)?,
                        "added": r.get::<_, i64>(10)?, "deleted": r.get::<_, i64>(11)? != 0, "error": r.get::<_, Option<String>>(12)?,
                        "version": r.get::<_, i64>(13)?
                    }))
                },
            )?;
            let progress = rows(c, "SELECT volume_id, page, page_count, finished, updated, device FROM progress WHERE user_id = ?1 AND seq > ?2", params![uid, since], |r| {
                Ok(json!({ "volumeId": r.get::<_, i64>(0)?, "page": r.get::<_, i64>(1)?, "pageCount": r.get::<_, i64>(2)?,
                           "finished": r.get::<_, i64>(3)? != 0, "updated": r.get::<_, i64>(4)?, "device": r.get::<_, Option<String>>(5)? }))
            })?;
            let series_state = rows(c, "SELECT series_id, status, score, reading_mode, updated FROM series_state WHERE user_id = ?1 AND seq > ?2", params![uid, since], |r| {
                Ok(json!({ "seriesId": r.get::<_, i64>(0)?, "status": r.get::<_, Option<String>>(1)?, "score": r.get::<_, Option<f64>>(2)?,
                           "readingMode": json_col(r.get(3)?), "updated": r.get::<_, i64>(4)? }))
            })?;
            let bookmarks = rows(c, "SELECT id, volume_id, page, note, created, updated, deleted FROM bookmarks WHERE user_id = ?1 AND seq > ?2", params![uid, since], |r| {
                Ok(json!({ "id": r.get::<_, String>(0)?, "volumeId": r.get::<_, i64>(1)?, "page": r.get::<_, i64>(2)?, "note": r.get::<_, Option<String>>(3)?,
                           "created": r.get::<_, i64>(4)?, "updated": r.get::<_, i64>(5)?, "deleted": r.get::<_, i64>(6)? != 0 }))
            })?;
            let collections = rows(c, "SELECT id, name, series, updated, deleted FROM collections WHERE user_id = ?1 AND seq > ?2", params![uid, since], |r| {
                Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "series": json_col(r.get(2)?),
                           "updated": r.get::<_, i64>(3)?, "deleted": r.get::<_, i64>(4)? != 0 }))
            })?;
            let sessions = rows(c, "SELECT id, volume_id, device, started, ended, pages FROM sessions WHERE user_id = ?1 AND seq > ?2", params![uid, since], |r| {
                Ok(json!({ "id": r.get::<_, String>(0)?, "volumeId": r.get::<_, i64>(1)?, "device": r.get::<_, Option<String>>(2)?,
                           "started": r.get::<_, i64>(3)?, "ended": r.get::<_, i64>(4)?, "pages": r.get::<_, i64>(5)? }))
            })?;
            let anilist_hidden = rows(c, "SELECT media_id, hidden FROM anilist_hidden WHERE user_id = ?1 AND seq > ?2", params![uid, since], |r| {
                Ok(json!({ "mediaId": r.get::<_, i64>(0)?, "hidden": r.get::<_, i64>(1)? != 0 }))
            })?;
            Ok(json!({ "seq": seq, "full": since == 0, "libraries": libraries, "series": series, "volumes": volumes, "progress": progress,
                       "seriesState": series_state, "bookmarks": bookmarks, "collections": collections, "sessions": sessions,
                       "anilistHidden": anilist_hidden }))
        })
        .await?;
    Ok(Json(out))
}

/// Server-sent events: library changes, scans, and other devices' reading positions.
async fn events(State(st): S, dev: Device) -> impl IntoResponse {
    let rx = st.events.subscribe();
    let uid = dev.user_id;
    let stream = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(move |e| async move {
        let e = e.ok()?;
        if let Event::Progress { user_id, .. } = &e {
            if *user_id != uid {
                return None;
            }
        }
        let data = serde_json::to_string(&e).ok()?;
        Some(Ok::<_, std::convert::Infallible>(axum::response::sse::Event::default().data(data)))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(20)))
}

// ---------- pages & covers ----------

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains(etag))
}

async fn page(State(st): S, _dev: Device, Path((id, n)): Path<(i64, usize)>, headers: HeaderMap) -> R<Response> {
    let v = media::volume(&st, id).await?.ok_or_else(|| err(StatusCode::NOT_FOUND, "That volume isn’t on the server any more."))?;
    if n >= v.pages.len() {
        return Err(err(StatusCode::NOT_FOUND, format!("This volume has {} pages.", v.pages.len())));
    }
    let etag = format!("\"{}-{}-{}\"", id, v.mtime, n);
    if etag_matches(&headers, &etag) {
        return Ok(StatusCode::NOT_MODIFIED.into_response());
    }
    let (bytes, mime) = media::page(&st, &v, n).await?;
    Ok((
        [(header::CONTENT_TYPE, mime.to_string()), (header::CACHE_CONTROL, "private, max-age=31536000, immutable".into()), (header::ETAG, etag)],
        bytes,
    )
        .into_response())
}

async fn send_cover(st: &Arc<AppState>, v: media::VolumeRef, headers: &HeaderMap) -> R<Response> {
    let etag = format!("\"c{}-{}\"", v.id, v.mtime);
    if etag_matches(headers, &etag) {
        return Ok(StatusCode::NOT_MODIFIED.into_response());
    }
    let p = media::cover(st, &v).await?;
    let bytes = tokio::fs::read(p).await?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg".to_string()), (header::CACHE_CONTROL, "private, max-age=86400".into()), (header::ETAG, etag)], bytes).into_response())
}

async fn volume_cover(State(st): S, _dev: Device, Path(id): Path<i64>, headers: HeaderMap) -> R<Response> {
    let v = media::volume(&st, id).await?.ok_or_else(|| err(StatusCode::NOT_FOUND, "Not found"))?;
    send_cover(&st, v, &headers).await
}

/// The cover of a series is its first volume's (lowest number, then name).
async fn series_cover(State(st): S, _dev: Device, Path(id): Path<i64>, headers: HeaderMap) -> R<Response> {
    let vid: Option<i64> = st
        .db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT v.id FROM volumes v JOIN series s ON s.id = v.series_id
                 WHERE (v.series_id = ?1 OR s.merged_into = ?1) AND v.deleted = 0 AND v.page_count > 0
                 ORDER BY v.issue_year DESC NULLS LAST, v.issue_number DESC, COALESCE(v.number_override, v.number) NULLS LAST, v.name LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
        })
        .await?;
    let vid = vid.ok_or_else(|| err(StatusCode::NOT_FOUND, "No volumes"))?;
    let v = media::volume(&st, vid).await?.ok_or_else(|| err(StatusCode::NOT_FOUND, "Not found"))?;
    send_cover(&st, v, &headers).await
}

// ---------- reading data (newest change wins) ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProgressIn {
    page: i64,
    page_count: i64,
    #[serde(default)]
    finished: bool,
    updated: Option<i64>,
}

async fn put_progress(State(st): S, dev: Device, Path(vid): Path<i64>, Json(p): Json<ProgressIn>) -> R<Json<Value>> {
    let uid = dev.user_id;
    let dname = dev.name.clone();
    let updated = p.updated.unwrap_or_else(now_ms).min(now_ms() + 60_000);
    let (won, seq, row) = st
        .db
        .write(move |tx| {
            let cur: Option<(i64, i64, i64, bool, String)> = tx
                .query_row("SELECT updated, page, page_count, finished, COALESCE(device, '') FROM progress WHERE user_id = ?1 AND volume_id = ?2", params![uid, vid], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0, r.get(4)?))
                })
                .optional()?;
            if let Some((u, page, pc, fin, d)) = &cur {
                if *u >= updated {
                    return Ok((false, 0, json!({ "volumeId": vid, "page": page, "pageCount": pc, "finished": fin, "updated": u, "device": d })));
                }
            }
            let seq = next_seq(tx)?;
            tx.execute(
                "INSERT INTO progress(user_id, volume_id, page, page_count, finished, updated, device, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(user_id, volume_id) DO UPDATE SET page = ?3, page_count = ?4, finished = ?5, updated = ?6, device = ?7, seq = ?8",
                params![uid, vid, p.page, p.page_count, p.finished, updated, dname, seq],
            )?;
            let finished_changed = cur.as_ref().is_none_or(|c| c.3 != p.finished);
            if finished_changed {
                tx.execute("UPDATE anilist SET dirty = 1 WHERE user_id = ?1", [uid])?;
            }
            Ok((true, seq, json!({ "volumeId": vid, "page": p.page, "pageCount": p.page_count, "finished": p.finished, "updated": updated, "device": dname })))
        })
        .await?;
    if won {
        st.emit(Event::Progress { seq, volume_id: vid, page: p.page, page_count: p.page_count, device: dev.name.clone(), device_id: dev.id, user_id: uid });
        if p.finished {
            st.anilist_now.notify_one();
        }
    }
    Ok(Json(json!({ "accepted": won, "progress": row })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateIn {
    status: Option<String>,
    score: Option<f64>,
    reading_mode: Option<Value>,
    updated: Option<i64>,
}

async fn put_series_state(State(st): S, dev: Device, Path(sid): Path<i64>, Json(s): Json<StateIn>) -> R<Json<Value>> {
    let uid = dev.user_id;
    let updated = s.updated.unwrap_or_else(now_ms);
    let won = st
        .db
        .write(move |tx| {
            let cur: Option<i64> = tx.query_row("SELECT updated FROM series_state WHERE user_id = ?1 AND series_id = ?2", params![uid, sid], |r| r.get(0)).optional()?;
            if cur.is_some_and(|u| u >= updated) {
                return Ok(false);
            }
            let seq = next_seq(tx)?;
            let mode = s.reading_mode.map(|m| m.to_string());
            tx.execute(
                "INSERT INTO series_state(user_id, series_id, status, score, reading_mode, updated, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(user_id, series_id) DO UPDATE SET status = ?3, score = ?4, reading_mode = ?5, updated = ?6, seq = ?7",
                params![uid, sid, s.status, s.score, mode, updated, seq],
            )?;
            tx.execute("UPDATE anilist SET dirty = 1 WHERE user_id = ?1", [uid])?;
            Ok(true)
        })
        .await?;
    changed(&st).await;
    st.anilist_now.notify_one();
    Ok(Json(json!({ "accepted": won })))
}

#[derive(Deserialize)]
struct HiddenIn {
    hidden: bool,
}

/// "Don't Show in Library" on a missing AniList series, kept per person so every device agrees.
async fn put_anilist_hidden(State(st): S, dev: Device, Path(media_id): Path<i64>, Json(b): Json<HiddenIn>) -> R<Json<Value>> {
    let uid = dev.user_id;
    st.db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            tx.execute(
                "INSERT INTO anilist_hidden(user_id, media_id, hidden, updated, seq) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(user_id, media_id) DO UPDATE SET hidden = ?3, updated = ?4, seq = ?5",
                params![uid, media_id, b.hidden as i64, now_ms(), seq],
            )?;
            Ok(())
        })
        .await?;
    changed(&st).await;
    Ok(Json(json!({ "ok": true })))
}

async fn changed(st: &Arc<AppState>) {
    if let Ok(seq) = st.db.read(current_seq).await {
        st.emit(Event::Changed { seq });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BookmarkIn {
    volume_id: i64,
    page: i64,
    note: Option<String>,
    created: Option<i64>,
    updated: Option<i64>,
    #[serde(default)]
    deleted: bool,
}

async fn put_bookmark(State(st): S, dev: Device, Path(id): Path<String>, Json(b): Json<BookmarkIn>) -> R<Json<Value>> {
    let uid = dev.user_id;
    let updated = b.updated.unwrap_or_else(now_ms);
    let won = st
        .db
        .write(move |tx| {
            let cur: Option<i64> = tx.query_row("SELECT updated FROM bookmarks WHERE id = ?1 AND user_id = ?2", params![id, uid], |r| r.get(0)).optional()?;
            if cur.is_some_and(|u| u >= updated) {
                return Ok(false);
            }
            let seq = next_seq(tx)?;
            tx.execute(
                "INSERT INTO bookmarks(id, user_id, volume_id, page, note, created, updated, deleted, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(id) DO UPDATE SET page = ?4, note = ?5, updated = ?7, deleted = ?8, seq = ?9",
                params![id, uid, b.volume_id, b.page, b.note, b.created.unwrap_or(updated), updated, b.deleted, seq],
            )?;
            Ok(true)
        })
        .await?;
    changed(&st).await;
    Ok(Json(json!({ "accepted": won })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CollectionIn {
    name: String,
    #[serde(default)]
    series: Vec<i64>,
    updated: Option<i64>,
    #[serde(default)]
    deleted: bool,
}

async fn put_collection(State(st): S, dev: Device, Path(id): Path<String>, Json(cl): Json<CollectionIn>) -> R<Json<Value>> {
    let uid = dev.user_id;
    let updated = cl.updated.unwrap_or_else(now_ms);
    let won = st
        .db
        .write(move |tx| {
            let cur: Option<i64> = tx.query_row("SELECT updated FROM collections WHERE id = ?1 AND user_id = ?2", params![id, uid], |r| r.get(0)).optional()?;
            if cur.is_some_and(|u| u >= updated) {
                return Ok(false);
            }
            let seq = next_seq(tx)?;
            tx.execute(
                "INSERT INTO collections(id, user_id, name, series, updated, deleted, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET name = ?3, series = ?4, updated = ?5, deleted = ?6, seq = ?7",
                params![id, uid, cl.name, serde_json::to_string(&cl.series)?, updated, cl.deleted, seq],
            )?;
            Ok(true)
        })
        .await?;
    changed(&st).await;
    Ok(Json(json!({ "accepted": won })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIn {
    id: String,
    volume_id: i64,
    started: i64,
    ended: i64,
    #[serde(default)]
    pages: i64,
}

/// Reading sessions for stats; sent in batches, duplicates ignored.
async fn post_sessions(State(st): S, dev: Device, Json(list): Json<Vec<SessionIn>>) -> R<Json<Value>> {
    let uid = dev.user_id;
    let dname = dev.name.clone();
    let n = st
        .db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            let mut n = 0;
            for s in &list {
                n += tx.execute(
                    "INSERT OR IGNORE INTO sessions(id, user_id, volume_id, device, started, ended, pages, seq) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![s.id, uid, s.volume_id, dname, s.started, s.ended, s.pages, seq],
                )?;
            }
            Ok(n)
        })
        .await?;
    changed(&st).await;
    Ok(Json(json!({ "stored": n })))
}

// ---------- library edits (kept in the database; files are never renamed) ----------

async fn log_edit(st: &Arc<AppState>, series_id: i64, summary: String, device: String) {
    let _ = st
        .db
        .write(move |tx| Ok(tx.execute("INSERT INTO edits(series_id, summary, device, created) VALUES (?1, ?2, ?3, ?4)", params![series_id, summary, device, now_ms()])?))
        .await;
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeriesEdit {
    title: Option<String>,
    anilist_id: Option<i64>,
    #[serde(default)]
    clear_title: bool,
    #[serde(default)]
    clear_match: bool,
}

async fn edit_series(State(st): S, dev: Device, Path(id): Path<i64>, Json(e): Json<SeriesEdit>) -> R<Json<Value>> {
    let mut notes = Vec::new();
    if let Some(t) = e.title.clone().filter(|t| !t.trim().is_empty()) {
        let t2 = t.trim().to_string();
        st.db.write(move |tx| {
            let seq = next_seq(tx)?;
            Ok(tx.execute("UPDATE series SET title_override = ?2, seq = ?3 WHERE id = ?1", params![id, t2, seq])?)
        })
        .await?;
        notes.push(format!("Renamed to “{}”", t.trim()));
    } else if e.clear_title {
        st.db.write(move |tx| {
            let seq = next_seq(tx)?;
            Ok(tx.execute("UPDATE series SET title_override = NULL, seq = ?2 WHERE id = ?1", params![id, seq])?)
        })
        .await?;
        notes.push("Name reset to the folder name".into());
    }
    if let Some(aid) = e.anilist_id {
        let media = crate::anilist::fetch_media(&st, aid).await?;
        let title = media["title"]["romaji"].as_str().unwrap_or("").to_string();
        let js = media.to_string();
        st.db.write(move |tx| {
            let seq = next_seq(tx)?;
            Ok(tx.execute("UPDATE series SET anilist_id = ?2, anilist_json = ?3, match_state = 'manual', match_candidates = NULL, seq = ?4 WHERE id = ?1", params![id, aid, js, seq])?)
        })
        .await?;
        notes.push(format!("Matched to “{title}”"));
    } else if e.clear_match {
        st.db.write(move |tx| {
            let seq = next_seq(tx)?;
            Ok(tx.execute("UPDATE series SET anilist_id = NULL, anilist_json = NULL, match_state = 'kept', match_candidates = NULL, seq = ?2 WHERE id = ?1", params![id, seq])?)
        })
        .await?;
        notes.push("Kept without AniList".into());
    }
    for n in notes {
        log_edit(&st, id, n, dev.name.clone()).await;
    }
    lib_changed(&st).await;
    Ok(Json(json!({ "ok": true })))
}

async fn lib_changed(st: &Arc<AppState>) {
    if let Ok(seq) = st.db.read(current_seq).await {
        st.emit(Event::Library { seq });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VolumeEdit {
    number: Option<f64>,
    #[serde(default)]
    clear_number: bool,
}

async fn edit_volume(State(st): S, dev: Device, Path(id): Path<i64>, Json(e): Json<VolumeEdit>) -> R<Json<Value>> {
    let number = if e.clear_number { None } else { e.number };
    let (sid, name): (i64, String) = st
        .db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            tx.execute("UPDATE volumes SET number_override = ?2, seq = ?3 WHERE id = ?1", params![id, number, seq])?;
            Ok(tx.query_row("SELECT series_id, name FROM volumes WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?)
        })
        .await?;
    let summary = match number {
        Some(n) => format!("{name} is Volume {}", fmt_num(n)),
        None => format!("{name}: number reset"),
    };
    log_edit(&st, sid, summary, dev.name.clone()).await;
    lib_changed(&st).await;
    Ok(Json(json!({ "ok": true })))
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 { format!("{}", n as i64) } else { format!("{n}") }
}

#[derive(Deserialize)]
struct MergeIn {
    into: i64,
}

async fn merge(State(st): S, dev: Device, Path(id): Path<i64>, Json(m): Json<MergeIn>) -> R<Json<Value>> {
    if m.into == id {
        return Err(err(StatusCode::BAD_REQUEST, "A series can’t be merged into itself."));
    }
    let into = m.into;
    let (a, b): (String, String) = st
        .db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            tx.execute("UPDATE series SET merged_into = ?2, seq = ?3 WHERE id = ?1", params![id, into, seq])?;
            tx.execute("UPDATE series SET merged_into = ?2, seq = ?3 WHERE merged_into = ?1", params![id, into, seq])?;
            tx.execute("UPDATE volumes SET seq = ?2 WHERE series_id IN (SELECT id FROM series WHERE merged_into = ?1)", params![into, seq])?;
            let t = |sid: i64| tx.query_row("SELECT COALESCE(title_override, comic_series, name) FROM series WHERE id = ?1", [sid], |r| r.get::<_, String>(0));
            Ok((t(id)?, t(into)?))
        })
        .await?;
    log_edit(&st, into, format!("Merged “{a}” into “{b}”"), dev.name.clone()).await;
    lib_changed(&st).await;
    Ok(Json(json!({ "ok": true })))
}

async fn hide(State(st): S, dev: Device, Path(id): Path<i64>) -> R<Json<Value>> {
    let by = dev.name.clone();
    st.db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            Ok(tx.execute("UPDATE series SET hidden = 1, hidden_by = ?2, hidden_at = ?3, seq = ?4 WHERE id = ?1", params![id, by, now_ms(), seq])?)
        })
        .await?;
    lib_changed(&st).await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn unhide_series(st: &Arc<AppState>, id: i64) -> anyhow::Result<()> {
    st.db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            Ok(tx.execute("UPDATE series SET hidden = 0, hidden_by = NULL, hidden_at = NULL, seq = ?2 WHERE id = ?1", params![id, seq])?)
        })
        .await?;
    lib_changed(st).await;
    Ok(())
}

async fn unhide(State(st): S, _dev: Device, Path(id): Path<i64>) -> R<Json<Value>> {
    unhide_series(&st, id).await?;
    Ok(Json(json!({ "ok": true })))
}

/// Moves the series folder to the Recycle Bin on the PC. The app asks for confirmation first.
async fn delete_from_pc(State(st): S, dev: Device, Path(id): Path<i64>) -> R<Json<Value>> {
    let folder: Option<String> = st.db.read(move |c| Ok(c.query_row("SELECT folder FROM series WHERE id = ?1 AND deleted = 0", [id], |r| r.get(0)).optional()?)).await?;
    let folder = std::path::PathBuf::from(folder.ok_or_else(|| err(StatusCode::NOT_FOUND, "That series isn’t on the server any more."))?);
    let root = st.root();
    if !media::is_inside(&root, &folder) || folder == root {
        return Err(err(StatusCode::FORBIDDEN, "Only folders inside the book folder can be deleted."));
    }
    let f2 = folder.clone();
    tokio::task::spawn_blocking(move || crate::recycle::recycle(&f2)).await??;
    // drop the files from the series that was merged into this one too
    st.db
        .write(move |tx| {
            let seq = next_seq(tx)?;
            tx.execute("UPDATE series SET deleted = 1, deleted_from_app = 1, seq = ?2 WHERE id = ?1", params![id, seq])?;
            tx.execute("UPDATE volumes SET deleted = 1, seq = ?2 WHERE series_id = ?1", params![id, seq])?;
            Ok(())
        })
        .await?;
    log_edit(&st, id, format!("Moved to the Recycle Bin from {}", dev.name), dev.name.clone()).await;
    lib_changed(&st).await;
    Ok(Json(json!({ "ok": true })))
}

// ---------- uploads ----------

#[derive(Deserialize)]
struct UploadQ {
    library: String,
    series: String,
    filename: String,
}

fn clean_segment(s: &str) -> Option<String> {
    let t: String = s.chars().filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()).collect();
    let t = t.trim().trim_matches(|c: char| c == '.' || c.is_whitespace()).trim().to_string();
    if t.is_empty() || t == "." || t == ".." { None } else { Some(t) }
}

/// Writes an uploaded volume to <book folder>\<library>\<series>\<file>, then rescans.
async fn upload(State(st): S, _dev: Device, Query(q): Query<UploadQ>, req: Request) -> R<Json<Value>> {
    let lib = clean_segment(&q.library).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Bad library name"))?;
    let series = clean_segment(&q.series).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Bad series name"))?;
    let file = clean_segment(&q.filename).ok_or_else(|| err(StatusCode::BAD_REQUEST, "Bad file name"))?;
    if !crate::formats::is_volume_file(std::path::Path::new(&file)) {
        return Err(err(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Only CBZ, CBR, CB7, ZIP, RAR, 7Z, PDF and EPUB files can be uploaded."));
    }
    let root = st.root();
    let lib_dir = root.join(&lib);
    if !lib_dir.is_dir() {
        return Err(err(StatusCode::NOT_FOUND, format!("There’s no library called {lib}.")));
    }
    let dir = lib_dir.join(&series);
    tokio::fs::create_dir_all(&dir).await?;
    let mut dest = dir.join(&file);
    let stem = std::path::Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = crate::formats::ext_of(std::path::Path::new(&file));
    let mut n = 2;
    while dest.exists() {
        dest = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    let part = dest.with_extension(format!("{ext}.uploading"));
    let mut out = tokio::fs::File::create(&part).await?;
    let mut body = req.into_body().into_data_stream();
    let mut total = 0u64;
    let res: anyhow::Result<()> = async {
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            total += chunk.len() as u64;
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        Ok(())
    }
    .await;
    drop(out);
    if let Err(e) = res {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e.into());
    }
    tokio::fs::rename(&part, &dest).await?;
    st.scan_now.notify_one();
    Ok(Json(json!({ "ok": true, "bytes": total, "path": dest.strip_prefix(&root).unwrap_or(&dest).to_string_lossy() })))
}

