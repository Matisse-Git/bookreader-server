//! The status page at http://localhost:7878: first-run setup, status, devices + pairing QR, libraries,
//! settings, updates, and a password reset that only works on the PC itself.
use crate::auth::{err, hash_password, random_token, sha256_hex, verify_password, ApiError, WebUser};
use crate::db::{current_seq, next_seq, now_ms};
use crate::state::{AppState, Event};
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;

type S = State<Arc<AppState>>;
type R<T> = Result<T, ApiError>;

const INDEX: &str = include_str!("../web/index.html");
const JS: &str = include_str!("../web/app.js");
const CSS: &str = include_str!("../web/app.css");
const SESSION_DAYS: i64 = 30;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/", get(index))
        .route("/reset", get(index))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], JS) }))
        .route("/app.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8"), (header::CACHE_CONTROL, "no-cache")], CSS) }))
        .route("/admin/api/state", get(page_state))
        .route("/admin/api/setup", post(setup))
        .route("/admin/api/login", post(login))
        .route("/admin/api/logout", post(logout))
        .route("/admin/api/reset", post(reset))
        .route("/admin/api/status", get(status))
        .route("/admin/api/scan", post(scan))
        .route("/admin/api/devices", get(devices))
        .route("/admin/api/devices/{id}/revoke", post(revoke))
        .route("/admin/api/pairing", get(pairing))
        .route("/admin/api/pairing/new", post(new_pairing))
        .route("/admin/api/libraries", get(libraries))
        .route("/admin/api/series/{id}/unhide", post(unhide))
        .route("/admin/api/settings", post(settings))
        .route("/admin/api/account", post(account))
        .route("/admin/api/backup", post(backup_now))
        .route("/admin/api/update/check", post(update_check))
        .route("/admin/api/update/install", post(update_install))
        .route("/admin/api/anilist/disconnect", post(anilist_disconnect))
        .route("/admin/api/tray", get(tray_state))
        .route("/admin/api/tray/check", post(tray_check))
        .route("/admin/api/tray/install", post(tray_install))
}

async fn index() -> Html<&'static str> {
    Html(INDEX)
}

/// Setup and reset must come from this PC: a loopback connection addressed to a loopback name
/// (the Host check stops a web page from reaching it through DNS rebinding).
fn from_this_pc(addr: &SocketAddr, headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    let host = host.rsplit_once(':').filter(|(h, p)| !h.is_empty() && p.chars().all(|c| c.is_ascii_digit())).map(|(h, _)| h).unwrap_or(host);
    addr.ip().is_loopback() && matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

async fn user_count(st: &Arc<AppState>) -> R<i64> {
    Ok(st.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?)).await?)
}

fn session_cookie(token: &str, max_age: i64) -> String {
    format!("brs={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}")
}

async fn new_session(st: &Arc<AppState>, uid: i64) -> R<String> {
    let token = random_token(32);
    let h = sha256_hex(&token);
    let exp = now_ms() + SESSION_DAYS * 86_400_000;
    st.db
        .write(move |tx| {
            tx.execute("DELETE FROM web_sessions WHERE expires < ?1", [now_ms()])?;
            Ok(tx.execute("INSERT INTO web_sessions(token_hash, user_id, expires) VALUES (?1, ?2, ?3)", params![h, uid, exp])?)
        })
        .await?;
    Ok(session_cookie(&token, SESSION_DAYS * 86_400))
}

// ---------- signing in ----------

async fn page_state(State(st): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, user: Option<WebUser>) -> R<Json<Value>> {
    let cfg = st.cfg.read().clone();
    let users = user_count(&st).await?;
    let user_name = match &user {
        Some(u) => {
            let uid = u.user_id;
            st.db.read(move |c| Ok(c.query_row("SELECT name FROM users WHERE id = ?1", [uid], |r| r.get::<_, String>(0)).optional()?)).await?
        }
        None => None,
    };
    Ok(Json(json!({
        "setupNeeded": users == 0, "signedIn": user.is_some(), "userName": user_name, "local": from_this_pc(&addr, &headers),
        "server": { "name": cfg.name, "version": crate::config::VERSION, "root": cfg.root, "port": cfg.port,
                    "rootExists": cfg.root.is_dir() }
    })))
}

#[derive(Deserialize)]
struct SetupIn {
    name: String,
    password: String,
    root: Option<String>,
    #[serde(rename = "serverName")]
    server_name: Option<String>,
}

async fn setup(State(st): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<SetupIn>) -> R<Response> {
    if !from_this_pc(&addr, &headers) {
        return Err(err(StatusCode::FORBIDDEN, "Finish setup on the PC the server runs on."));
    }
    if user_count(&st).await? > 0 {
        return Err(err(StatusCode::CONFLICT, "This server is already set up. Sign in instead."));
    }
    let name = b.name.trim().to_string();
    if name.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "Enter your name."));
    }
    if b.password.chars().count() < 8 {
        return Err(err(StatusCode::BAD_REQUEST, "Use at least 8 characters for the password."));
    }
    apply_settings(&st, b.root.as_deref(), b.server_name.as_deref())?;
    let pw = hash_password(&b.password)?;
    let uid = st
        .db
        .write(move |tx| {
            tx.execute("INSERT INTO users(name, pw, created) VALUES (?1, ?2, ?3)", params![name, pw, now_ms()])?;
            Ok(tx.last_insert_rowid())
        })
        .await?;
    let cookie = new_session(&st, uid).await?;
    st.scan_now.notify_one();
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

#[derive(Deserialize)]
struct LoginIn {
    password: String,
}

async fn login(State(st): S, Json(b): Json<LoginIn>) -> R<Response> {
    let row: Option<(i64, String)> = st.db.read(|c| Ok(c.query_row("SELECT id, pw FROM users ORDER BY id LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)).await?;
    let Some((uid, stored)) = row else { return Err(err(StatusCode::CONFLICT, "Set up the server first.")) };
    let ok = tokio::task::spawn_blocking(move || verify_password(&b.password, &stored)).await.unwrap_or(false);
    if !ok {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        return Err(err(StatusCode::UNAUTHORIZED, "That password isn’t right."));
    }
    let cookie = new_session(&st, uid).await?;
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

async fn logout(State(st): S, headers: HeaderMap) -> R<Response> {
    let token = headers
        .get(header::COOKIE)
        .and_then(|c| c.to_str().ok())
        .and_then(|c| c.split(';').find_map(|kv| kv.trim().strip_prefix("brs=").map(String::from)));
    if let Some(t) = token {
        let h = sha256_hex(&t);
        st.db.write(move |tx| Ok(tx.execute("DELETE FROM web_sessions WHERE token_hash = ?1", [h])?)).await?;
    }
    Ok(([(header::SET_COOKIE, session_cookie("", 0))], Json(json!({ "ok": true }))).into_response())
}

#[derive(Deserialize)]
struct ResetIn {
    password: String,
}

/// Forgot the password: only from the PC itself (Start menu › BookReader Server › Reset Password).
async fn reset(State(st): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, Json(b): Json<ResetIn>) -> R<Response> {
    if !from_this_pc(&addr, &headers) {
        return Err(err(StatusCode::FORBIDDEN, "The password can only be reset on the PC the server runs on."));
    }
    if b.password.chars().count() < 8 {
        return Err(err(StatusCode::BAD_REQUEST, "Use at least 8 characters for the password."));
    }
    let pw = hash_password(&b.password)?;
    let uid: Option<i64> = st
        .db
        .write(move |tx| {
            let uid: Option<i64> = tx.query_row("SELECT id FROM users ORDER BY id LIMIT 1", [], |r| r.get(0)).optional()?;
            if let Some(uid) = uid {
                tx.execute("UPDATE users SET pw = ?2 WHERE id = ?1", params![uid, pw])?;
                tx.execute("DELETE FROM web_sessions", [])?;
            }
            Ok(uid)
        })
        .await?;
    let uid = uid.ok_or_else(|| err(StatusCode::CONFLICT, "Set up the server first."))?;
    let cookie = new_session(&st, uid).await?;
    Ok(([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response())
}

// ---------- status ----------

async fn status(State(st): S, user: WebUser) -> R<Json<Value>> {
    let cfg = st.cfg.read().clone();
    let uid = user.user_id;
    let (libs, warnings, devices, matches, anilist, last_backup) = st
        .db
        .read(move |c| {
            let mut q = c.prepare(
                "SELECT l.name,
                   (SELECT COUNT(*) FROM series s WHERE s.library_id = l.id AND s.deleted = 0 AND s.merged_into IS NULL),
                   (SELECT COUNT(*) FROM volumes v JOIN series s ON s.id = v.series_id WHERE s.library_id = l.id AND v.deleted = 0),
                   (SELECT COALESCE(SUM(v.size), 0) FROM volumes v JOIN series s ON s.id = v.series_id WHERE s.library_id = l.id AND v.deleted = 0),
                   (SELECT COUNT(*) FROM series s WHERE s.library_id = l.id AND s.deleted = 0 AND s.kind = 'magazine')
                 FROM libraries l WHERE l.deleted = 0 ORDER BY l.name COLLATE NOCASE",
            )?;
            let libs: Vec<Value> = q
                .query_map([], |r| {
                    Ok(json!({ "name": r.get::<_, String>(0)?, "series": r.get::<_, i64>(1)?, "volumes": r.get::<_, i64>(2)?,
                               "size": r.get::<_, i64>(3)?, "magazines": r.get::<_, i64>(4)? }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut q = c.prepare("SELECT path, kind, title, detail, created FROM warnings ORDER BY created DESC")?;
            let warnings: Vec<Value> = q
                .query_map([], |r| {
                    Ok(json!({ "path": r.get::<_, String>(0)?, "kind": r.get::<_, String>(1)?, "title": r.get::<_, String>(2)?,
                               "detail": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)? }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let devices: i64 = c.query_row("SELECT COUNT(*) FROM devices WHERE revoked = 0", [], |r| r.get(0))?;
            let mut q = c.prepare("SELECT match_state, COUNT(*) FROM series WHERE deleted = 0 AND merged_into IS NULL AND kind = 'manga' GROUP BY match_state")?;
            let mut matches = serde_json::Map::new();
            for r in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (k, n) = r?;
                matches.insert(k, json!(n));
            }
            let anilist = c
                .query_row("SELECT viewer, last_sync, error FROM anilist WHERE user_id = ?1", [uid], |r| {
                    Ok(json!({ "viewer": r.get::<_, Option<String>>(0)?, "lastSync": r.get::<_, Option<i64>>(1)?, "error": r.get::<_, Option<String>>(2)? }))
                })
                .optional()?;
            let last_backup: Option<i64> = c.query_row("SELECT v FROM meta WHERE k = 'last_backup'", [], |r| r.get(0)).optional()?;
            Ok((libs, warnings, devices, matches, anilist, last_backup))
        })
        .await?;
    let scan = st.scan.lock().clone();
    let update = st.update.lock().clone();
    let a = crate::net::addresses(cfg.port);
    Ok(Json(json!({
        "server": { "name": cfg.name, "version": crate::config::VERSION, "root": cfg.root, "rootExists": cfg.root.is_dir(),
                    "port": cfg.port, "uptime": st.started.elapsed().as_secs(), "pdf": crate::pdf::available(),
                    "data": st.paths.data },
        "addresses": a,
        "libraries": libs,
        "scan": { "running": scan.running, "library": scan.library, "done": scan.done, "total": scan.total,
                  "lastFinished": scan.last_finished, "lastDurationMs": scan.last_duration_ms },
        "warnings": warnings,
        "devices": devices,
        "matches": matches,
        "anilist": anilist,
        "lastBackup": last_backup,
        "update": update,
    })))
}

async fn scan(State(st): S, _u: WebUser) -> R<Json<Value>> {
    st.scan_now.notify_one();
    Ok(Json(json!({ "ok": true })))
}

// ---------- devices & pairing ----------

async fn devices(State(st): S, _u: WebUser) -> R<Json<Value>> {
    let list: Vec<Value> = st
        .db
        .read(|c| {
            let mut q = c.prepare("SELECT id, name, kind, created, last_seen, last_addr FROM devices WHERE revoked = 0 ORDER BY COALESCE(last_seen, created) DESC")?;
            let r = q
                .query_map([], |r| {
                    Ok(json!({ "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                               "created": r.get::<_, i64>(3)?, "lastSeen": r.get::<_, Option<i64>>(4)?, "lastAddr": r.get::<_, Option<String>>(5)? }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(r)
        })
        .await?;
    Ok(Json(json!({ "devices": list })))
}

async fn revoke(State(st): S, _u: WebUser, Path(id): Path<i64>) -> R<Json<Value>> {
    st.db.write(move |tx| Ok(tx.execute("UPDATE devices SET revoked = 1 WHERE id = ?1", [id])?)).await?;
    st.seen.lock().remove(&id);
    Ok(Json(json!({ "ok": true })))
}

fn pairing_json(st: &AppState, renew: bool) -> Value {
    let p = crate::net::pairing(st, renew);
    let url = crate::net::pair_url(st, &p.code);
    let cfg = st.cfg.read().clone();
    json!({ "code": p.code, "expires": p.expires, "url": url, "qr": crate::net::qr_svg(&url), "addresses": crate::net::addresses(cfg.port) })
}

async fn pairing(State(st): S, _u: WebUser) -> R<Json<Value>> {
    Ok(Json(pairing_json(&st, false)))
}

async fn new_pairing(State(st): S, _u: WebUser) -> R<Json<Value>> {
    Ok(Json(pairing_json(&st, true)))
}

// ---------- libraries ----------

async fn libraries(State(st): S, _u: WebUser) -> R<Json<Value>> {
    let (hidden, deleted, edits) = st
        .db
        .read(|c| {
            let title = "COALESCE(s.title_override, s.comic_series, s.name)";
            let mut q = c.prepare(&format!(
                "SELECT s.id, {title}, l.name, s.hidden_by, s.hidden_at FROM series s JOIN libraries l ON l.id = s.library_id
                 WHERE s.hidden = 1 AND s.deleted = 0 ORDER BY s.hidden_at DESC"
            ))?;
            let hidden: Vec<Value> = q
                .query_map([], |r| {
                    Ok(json!({ "id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?, "library": r.get::<_, String>(2)?,
                               "by": r.get::<_, Option<String>>(3)?, "at": r.get::<_, Option<i64>>(4)? }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut q = c.prepare(&format!(
                "SELECT s.id, {title}, l.name, s.folder, s.updated FROM series s JOIN libraries l ON l.id = s.library_id
                 WHERE s.deleted_from_app = 1 ORDER BY s.updated DESC LIMIT 50"
            ))?;
            let deleted: Vec<Value> = q
                .query_map([], |r| {
                    Ok(json!({ "id": r.get::<_, i64>(0)?, "title": r.get::<_, String>(1)?, "library": r.get::<_, String>(2)?,
                               "folder": r.get::<_, String>(3)?, "at": r.get::<_, i64>(4)? }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut q = c.prepare(&format!(
                "SELECT e.id, e.series_id, {title}, e.summary, e.device, e.created FROM edits e LEFT JOIN series s ON s.id = e.series_id
                 ORDER BY e.created DESC LIMIT 50"
            ))?;
            let edits: Vec<Value> = q
                .query_map([], |r| {
                    Ok(json!({ "id": r.get::<_, i64>(0)?, "seriesId": r.get::<_, i64>(1)?, "title": r.get::<_, Option<String>>(2)?,
                               "summary": r.get::<_, String>(3)?, "device": r.get::<_, Option<String>>(4)?, "at": r.get::<_, i64>(5)? }))
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok((hidden, deleted, edits))
        })
        .await?;
    Ok(Json(json!({ "hidden": hidden, "deletedFromApp": deleted, "edits": edits })))
}

async fn unhide(State(st): S, _u: WebUser, Path(id): Path<i64>) -> R<Json<Value>> {
    crate::api::unhide_series(&st, id).await?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- settings ----------

fn apply_settings(st: &Arc<AppState>, root: Option<&str>, name: Option<&str>) -> R<bool> {
    let mut cfg = st.cfg.read().clone();
    let mut root_changed = false;
    if let Some(r) = root.map(str::trim).filter(|r| !r.is_empty()) {
        let p = std::path::PathBuf::from(r.trim_matches('"'));
        if !p.is_dir() {
            return Err(err(StatusCode::BAD_REQUEST, format!("There’s no folder at {}.", p.display())));
        }
        root_changed = p != cfg.root;
        cfg.root = p;
    }
    if let Some(n) = name.map(str::trim).filter(|n| !n.is_empty()) {
        cfg.name = n.chars().take(40).collect();
    }
    cfg.save(&st.paths)?;
    *st.cfg.write() = cfg;
    Ok(root_changed)
}

#[derive(Deserialize)]
struct SettingsIn {
    root: Option<String>,
    name: Option<String>,
}

async fn settings(State(st): S, _u: WebUser, Json(b): Json<SettingsIn>) -> R<Json<Value>> {
    if apply_settings(&st, b.root.as_deref(), b.name.as_deref())? {
        st.scan_now.notify_one();
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AccountIn {
    name: Option<String>,
    current: Option<String>,
    password: Option<String>,
}

async fn account(State(st): S, u: WebUser, Json(b): Json<AccountIn>) -> R<Json<Value>> {
    let uid = u.user_id;
    if let Some(newpw) = b.password.filter(|p| !p.is_empty()) {
        if newpw.chars().count() < 8 {
            return Err(err(StatusCode::BAD_REQUEST, "Use at least 8 characters for the password."));
        }
        let stored: String = st.db.read(move |c| Ok(c.query_row("SELECT pw FROM users WHERE id = ?1", [uid], |r| r.get(0))?)).await?;
        let cur = b.current.unwrap_or_default();
        if !tokio::task::spawn_blocking(move || verify_password(&cur, &stored)).await.unwrap_or(false) {
            return Err(err(StatusCode::UNAUTHORIZED, "The current password isn’t right."));
        }
        let pw = hash_password(&newpw)?;
        st.db.write(move |tx| Ok(tx.execute("UPDATE users SET pw = ?2 WHERE id = ?1", params![uid, pw])?)).await?;
    }
    if let Some(n) = b.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) {
        st.db.write(move |tx| Ok(tx.execute("UPDATE users SET name = ?2 WHERE id = ?1", params![uid, n])?)).await?;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn backup_now(State(st): S, _u: WebUser) -> R<Json<Value>> {
    let s = st.clone();
    let path = tokio::task::spawn_blocking(move || crate::backup::backup_once(&s)).await??;
    Ok(Json(json!({ "ok": true, "path": path })))
}

async fn update_check(State(st): S, _u: WebUser) -> R<Json<Value>> {
    crate::update::check(&st).await.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("Couldn’t check for updates: {e:#}")))?;
    Ok(Json(json!({ "update": st.update.lock().clone() })))
}

async fn update_install(State(st): S, _u: WebUser) -> R<Json<Value>> {
    start_install(&st)
}

fn start_install(st: &Arc<AppState>) -> R<Json<Value>> {
    let s = st.clone();
    {
        let mut u = st.update.lock();
        let Some(info) = u.as_mut() else { return Err(err(StatusCode::CONFLICT, "No update is waiting.")) };
        if info.installing {
            return Ok(Json(json!({ "ok": true })));
        }
        info.installing = true;
        info.error = None;
    }
    tokio::spawn(async move { crate::update::install(s).await });
    Ok(Json(json!({ "ok": true })))
}

async fn anilist_disconnect(State(st): S, u: WebUser) -> R<Json<Value>> {
    let uid = u.user_id;
    st.db
        .write(move |tx| {
            tx.execute("DELETE FROM anilist WHERE user_id = ?1", [uid])?;
            Ok(next_seq(tx)?)
        })
        .await?;
    if let Ok(seq) = st.db.read(current_seq).await {
        st.emit(Event::Changed { seq });
    }
    Ok(Json(json!({ "ok": true })))
}

// The tray icon on this PC asks for the server's state and can check for and install updates. Only from
// this PC (like the password reset); the update itself is still checked against the release's digest.

fn tray_only(addr: &SocketAddr, headers: &HeaderMap) -> R<()> {
    if from_this_pc(addr, headers) { Ok(()) } else { Err(err(StatusCode::FORBIDDEN, "Only the BookReader Server icon on this PC can use this.")) }
}

fn tray_json(st: &Arc<AppState>) -> Value {
    let update = st.update.lock().clone();
    json!({
        "version": crate::config::VERSION,
        "name": st.cfg.read().name.clone(),
        "update": update.map(|u| json!({ "version": u.version, "installing": u.installing, "progress": u.progress, "error": u.error })),
    })
}

async fn tray_state(State(st): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> R<Json<Value>> {
    tray_only(&addr, &headers)?;
    Ok(Json(tray_json(&st)))
}

async fn tray_check(State(st): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> R<Json<Value>> {
    tray_only(&addr, &headers)?;
    crate::update::check(&st).await.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("Couldn’t check for updates: {e:#}")))?;
    Ok(Json(tray_json(&st)))
}

async fn tray_install(State(st): S, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> R<Json<Value>> {
    tray_only(&addr, &headers)?;
    start_install(&st)
}
