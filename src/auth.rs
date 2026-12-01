//! One random key per paired device (stored hashed); a password and cookie for the status page.
use crate::db::now_ms;
use crate::state::AppState;
use anyhow::Result;
use argon2::Argon2;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::sync::Arc;

pub fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::fill(&mut b[..]);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn hash_password(pw: &str) -> Result<String> {
    let mut salt = [0u8; 16];
    rand::fill(&mut salt);
    let mut out = [0u8; 32];
    Argon2::default().hash_password_into(pw.as_bytes(), &salt, &mut out).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(format!("argon2id${}${}", hex::encode(salt), hex::encode(out)))
}

pub fn verify_password(pw: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 3 {
        return false;
    }
    let (Ok(salt), Ok(want)) = (hex::decode(parts[1]), hex::decode(parts[2])) else { return false };
    let mut out = vec![0u8; want.len()];
    if Argon2::default().hash_password_into(pw.as_bytes(), &salt, &mut out).is_err() {
        return false;
    }
    // constant-time compare
    out.iter().zip(want.iter()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0 && out.len() == want.len()
}

pub struct ApiError(pub StatusCode, pub String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, axum::Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        let e: anyhow::Error = e.into();
        tracing::warn!("request failed: {e:#}");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

pub fn err(code: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError(code, msg.into())
}

/// A paired device, from `Authorization: Bearer <key>` (or `?key=` for image URLs).
#[derive(Clone, Debug)]
pub struct Device {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
}

fn bearer(parts: &Parts) -> Option<String> {
    if let Some(h) = parts.headers.get("authorization").and_then(|h| h.to_str().ok()) {
        if let Some(t) = h.strip_prefix("Bearer ") {
            return Some(t.trim().to_string());
        }
    }
    parts.uri.query().and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("key=").map(|s| s.to_string())))
}

impl FromRequestParts<Arc<AppState>> for Device {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        let key = bearer(parts).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "This device isn’t paired."))?;
        let h = sha256_hex(&key);
        let dev = st
            .db
            .read(move |c| {
                Ok(c.query_row("SELECT id, user_id, name FROM devices WHERE key_hash = ?1 AND revoked = 0", [h], |r| {
                    Ok(Device { id: r.get(0)?, user_id: r.get(1)?, name: r.get(2)? })
                })
                .optional()?)
            })
            .await?
            .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "This device was signed out on the server. Pair it again."))?;
        // note when it was last seen, at most once a minute
        let now = now_ms();
        let stale = st.seen.lock().get(&dev.id).is_none_or(|t| now - t > 60_000);
        if stale {
            st.seen.lock().insert(dev.id, now);
            let addr = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip().to_string());
            let id = dev.id;
            let _ = st.db.write(move |tx| Ok(tx.execute("UPDATE devices SET last_seen = ?2, last_addr = ?3 WHERE id = ?1", rusqlite::params![id, now, addr])?)).await;
        }
        Ok(dev)
    }
}

/// The status page's signed-in owner (cookie `brs`).
#[derive(Clone, Debug)]
pub struct WebUser {
    pub user_id: i64,
}

pub fn cookie_token(parts: &Parts) -> Option<String> {
    let c = parts.headers.get("cookie")?.to_str().ok()?;
    c.split(';').find_map(|kv| kv.trim().strip_prefix("brs=").map(|s| s.to_string()))
}

impl FromRequestParts<Arc<AppState>> for WebUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<AppState>) -> Result<Self, Self::Rejection> {
        let t = cookie_token(parts).ok_or_else(|| err(StatusCode::UNAUTHORIZED, "Sign in first."))?;
        let h = sha256_hex(&t);
        let now = now_ms();
        let uid = st
            .db
            .read(move |c| Ok(c.query_row("SELECT user_id FROM web_sessions WHERE token_hash = ?1 AND expires > ?2", rusqlite::params![h, now], |r| r.get::<_, i64>(0)).optional()?))
            .await?
            .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "Sign in first."))?;
        Ok(WebUser { user_id: uid })
    }
}

impl axum::extract::OptionalFromRequestParts<Arc<AppState>> for WebUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &Arc<AppState>) -> Result<Option<Self>, Self::Rejection> {
        match <WebUser as FromRequestParts<Arc<AppState>>>::from_request_parts(parts, st).await {
            Ok(u) => Ok(Some(u)),
            Err(ApiError(StatusCode::UNAUTHORIZED, _)) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

