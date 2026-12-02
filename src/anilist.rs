//! AniList: the server matches series to AniList entries and, once an app hands over a token, keeps the
//! account's progress in step. Magazines are never matched.
use crate::auth::{err, ApiError, Device};
use crate::db::{next_seq, now_ms};
use crate::state::{AppState, Event};
use anyhow::{bail, Result};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const URL: &str = "https://graphql.anilist.co";
const MEDIA_FIELDS: &str = "id idMal title { romaji english native } synonyms coverImage { extraLarge large color } bannerImage
    description(asHtml: false) genres status format volumes chapters averageScore isAdult countryOfOrigin siteUrl startDate { year }
    staff(perPage: 4, sort: RELEVANCE) { edges { role node { name { full } } } }";

async fn gql(st: &AppState, query: &str, vars: Value, token: Option<&str>) -> Result<Value> {
    let mut req = st.http.post(URL).json(&json!({ "query": query, "variables": vars }));
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let res = req.send().await?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if status.as_u16() == 429 {
        bail!("rate limited");
    }
    if !status.is_success() {
        let msg = body["errors"][0]["message"].as_str().unwrap_or("request failed");
        // "validation" errors say which field AniList refused.
        let detail = body["errors"][0]["validation"].as_object().map(|v| {
            v.iter().map(|(k, m)| format!("{k}: {}", m[0].as_str().unwrap_or("invalid"))).collect::<Vec<_>>().join("; ")
        });
        match detail {
            Some(d) if !d.is_empty() => bail!("AniList: {msg} ({d})"),
            _ => bail!("AniList: {msg} ({status})"),
        }
    }
    Ok(body["data"].clone())
}

pub async fn fetch_media(st: &AppState, id: i64) -> Result<Value> {
    let q = format!("query($id: Int) {{ Media(id: $id, type: MANGA) {{ {MEDIA_FIELDS} }} }}");
    let d = gql(st, &q, json!({ "id": id }), None).await?;
    Ok(d["Media"].clone())
}

async fn search_media(st: &AppState, text: &str) -> Result<Vec<Value>> {
    let q = format!("query($q: String) {{ Page(perPage: 8) {{ media(search: $q, type: MANGA, sort: SEARCH_MATCH) {{ {MEDIA_FIELDS} }} }} }}");
    let d = gql(st, &q, json!({ "q": text }), None).await?;
    Ok(d["Page"]["media"].as_array().cloned().unwrap_or_default())
}

fn norm(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    1.0 - prev[b.len()] as f64 / a.len().max(b.len()) as f64
}

fn best_score(title: &str, m: &Value) -> f64 {
    let mut names: Vec<String> = ["romaji", "english", "native"].iter().filter_map(|k| m["title"][k].as_str().map(String::from)).collect();
    if let Some(syn) = m["synonyms"].as_array() {
        names.extend(syn.iter().filter_map(|s| s.as_str().map(String::from)));
    }
    names.iter().map(|n| similarity(title, n)).fold(0.0, f64::max)
}

fn candidate(m: &Value, score: f64) -> Value {
    json!({ "id": m["id"], "title": m["title"], "cover": m["coverImage"]["large"], "format": m["format"],
            "year": m["startDate"]["year"], "volumes": m["volumes"], "status": m["status"], "score": (score * 100.0).round() / 100.0 })
}

/// Matches new series in the background: confident matches are kept, the rest go to Needs Review.
async fn match_round(st: &Arc<AppState>) -> Result<usize> {
    let todo: Vec<(i64, String)> = st
        .db
        .read(|c| {
            let mut q = c.prepare(
                "SELECT id, COALESCE(title_override, comic_series, name) FROM series
                 WHERE match_state = 'pending' AND kind = 'manga' AND deleted = 0 AND merged_into IS NULL LIMIT 30",
            )?;
            let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(|r| r.ok()).collect();
            Ok(r)
        })
        .await?;
    let mut n = 0;
    for (id, title) in todo {
        let results = match search_media(st, &title).await {
            Ok(r) => r,
            Err(e) => {
                tracing::info!("AniList search paused: {e:#}");
                tokio::time::sleep(Duration::from_secs(60)).await;
                break;
            }
        };
        let mut scored: Vec<(f64, &Value)> = results.iter().map(|m| (best_score(&title, m), m)).collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let top = scored.first().map(|s| s.0).unwrap_or(0.0);
        let second = scored.get(1).map(|s| s.0).unwrap_or(0.0);
        let confident = top >= 0.92 && (top - second >= 0.04 || top == 1.0);
        let cands: Vec<Value> = scored.iter().take(6).map(|(s, m)| candidate(m, *s)).collect();
        let best = scored.first().map(|(_, m)| (*m).clone());
        st.db
            .write(move |tx| {
                let seq = next_seq(tx)?;
                match (confident, best) {
                    (true, Some(m)) => tx.execute(
                        "UPDATE series SET anilist_id = ?2, anilist_json = ?3, match_state = 'auto', match_candidates = NULL, seq = ?4 WHERE id = ?1",
                        params![id, m["id"].as_i64(), m.to_string(), seq],
                    )?,
                    _ => tx.execute(
                        "UPDATE series SET match_state = ?2, match_candidates = ?3, seq = ?4 WHERE id = ?1",
                        params![id, if cands.is_empty() { "none" } else { "review" }, serde_json::to_string(&cands)?, seq],
                    )?,
                };
                Ok(())
            })
            .await?;
        n += 1;
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    Ok(n)
}

fn status_for(s: Option<&str>) -> Option<&'static str> {
    Some(match s? {
        "reading" => "CURRENT",
        "completed" => "COMPLETED",
        "planToRead" | "planning" => "PLANNING",
        "onHold" | "paused" => "PAUSED",
        "dropped" => "DROPPED",
        _ => return None,
    })
}

/// Pushes volumes read, status and score for every matched series that changed since the last push.
async fn sync_round(st: &Arc<AppState>) -> Result<()> {
    let users: Vec<(i64, String)> = st
        .db
        .read(|c| {
            c.execute_batch("CREATE TABLE IF NOT EXISTS anilist_pushed(user_id INTEGER, series_id INTEGER, payload TEXT, PRIMARY KEY(user_id, series_id))")?;
            let mut q = c.prepare("SELECT user_id, token FROM anilist WHERE dirty = 1")?;
            let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.filter_map(|r| r.ok()).collect();
            Ok(r)
        })
        .await?;
    for (uid, token) in users {
        let items: Vec<(i64, i64, Option<f64>, Option<String>, Option<f64>, Option<String>)> = st
            .db
            .read(move |c| {
                let mut q = c.prepare(
                    "SELECT s.id, s.anilist_id,
                       (SELECT MAX(COALESCE(v.number_override, v.number)) FROM volumes v JOIN series s2 ON s2.id = v.series_id
                         JOIN progress p ON p.volume_id = v.id AND p.user_id = ?1 AND p.finished = 1
                         WHERE (s2.id = s.id OR s2.merged_into = s.id) AND v.deleted = 0),
                       st.status, st.score, ap.payload
                     FROM series s LEFT JOIN series_state st ON st.series_id = s.id AND st.user_id = ?1
                     LEFT JOIN anilist_pushed ap ON ap.series_id = s.id AND ap.user_id = ?1
                     WHERE s.anilist_id IS NOT NULL AND s.deleted = 0 AND s.merged_into IS NULL",
                )?;
                let r = q.query_map([uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.filter_map(|r| r.ok()).collect();
                Ok(r)
            })
            .await?;
        let mut failed = None;
        for (sid, aid, vols, status, score, pushed) in items {
            let vols = vols.map(|v| v.floor() as i64);
            let status = status_for(status.as_deref()).or(if vols.is_some() { Some("CURRENT") } else { None });
            let Some(status) = status else { continue };
            let score_raw = score.map(|s| if s <= 10.0 { (s * 10.0).round() as i64 } else { s.round() as i64 });
            // AniList refuses explicit nulls ("validation"): leave out what isn't known.
            let mut payload = json!({ "mediaId": aid, "status": status });
            if let Some(v) = vols {
                payload["progressVolumes"] = json!(v);
            }
            if let Some(s) = score_raw.filter(|s| *s > 0) {
                payload["scoreRaw"] = json!(s);
            }
            if pushed.as_deref() == Some(payload.to_string().as_str()) {
                continue;
            }
            let m = "mutation($mediaId: Int, $progressVolumes: Int, $status: MediaListStatus, $scoreRaw: Int) {
                SaveMediaListEntry(mediaId: $mediaId, progressVolumes: $progressVolumes, status: $status, scoreRaw: $scoreRaw) { id } }";
            match gql(st, m, payload.clone(), Some(&token)).await {
                Ok(_) => {
                    let p = payload.to_string();
                    st.db
                        .write(move |tx| Ok(tx.execute("INSERT OR REPLACE INTO anilist_pushed(user_id, series_id, payload) VALUES (?1, ?2, ?3)", params![uid, sid, p])?))
                        .await?;
                }
                Err(e) => {
                    failed = Some(format!("{e:#}"));
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
        let ok = failed.is_none();
        st.db
            .write(move |tx| {
                Ok(tx.execute(
                    "UPDATE anilist SET dirty = ?2, last_sync = CASE WHEN ?3 THEN ?4 ELSE last_sync END, error = ?5 WHERE user_id = ?1",
                    params![uid, !ok, ok, now_ms(), failed],
                )?)
            })
            .await?;
    }
    Ok(())
}

pub async fn run(st: Arc<AppState>) {
    tokio::time::sleep(Duration::from_secs(5)).await;
    loop {
        match match_round(&st).await {
            Ok(n) if n > 0 => {
                if let Ok(seq) = st.db.read(crate::db::current_seq).await {
                    st.emit(Event::Library { seq });
                }
                continue; // more to do
            }
            Err(e) => tracing::warn!("AniList matching: {e:#}"),
            _ => {}
        }
        if let Err(e) = sync_round(&st).await {
            tracing::warn!("AniList sync: {e:#}");
        }
        tokio::select! {
            _ = st.anilist_now.notified() => { tokio::time::sleep(Duration::from_secs(3)).await; }
            _ = tokio::time::sleep(Duration::from_secs(1800)) => {}
        }
    }
}

// ---------- API ----------

pub async fn status(State(st): State<Arc<AppState>>, dev: Device) -> Result<Json<Value>, ApiError> {
    let uid = dev.user_id;
    let row: Option<(Option<String>, Option<i64>, Option<String>)> = st
        .db
        .read(move |c| Ok(c.query_row("SELECT viewer, last_sync, error FROM anilist WHERE user_id = ?1", [uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?))
        .await?;
    Ok(Json(match row {
        Some((viewer, last, error)) => json!({ "connected": true, "viewer": viewer, "lastSync": last, "error": error }),
        None => json!({ "connected": false }),
    }))
}

#[derive(Deserialize)]
pub struct ConnectIn {
    token: String,
}

/// The app signs in to AniList once and hands the token to the server, which syncs from then on.
pub async fn connect(State(st): State<Arc<AppState>>, dev: Device, Json(c): Json<ConnectIn>) -> Result<Json<Value>, ApiError> {
    let d = gql(&st, "query { Viewer { id name } }", json!({}), Some(&c.token)).await.map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let name = d["Viewer"]["name"].as_str().unwrap_or("").to_string();
    let vid = d["Viewer"]["id"].as_i64();
    let uid = dev.user_id;
    let (n2, tok) = (name.clone(), c.token.clone());
    st.db
        .write(move |tx| {
            tx.execute(
                "INSERT INTO anilist(user_id, token, viewer, viewer_id, dirty) VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT(user_id) DO UPDATE SET token = ?2, viewer = ?3, viewer_id = ?4, dirty = 1, error = NULL",
                params![uid, tok, n2, vid],
            )?;
            Ok(())
        })
        .await?;
    st.anilist_now.notify_one();
    Ok(Json(json!({ "connected": true, "viewer": name })))
}

pub async fn disconnect(State(st): State<Arc<AppState>>, dev: Device) -> Result<Json<Value>, ApiError> {
    let uid = dev.user_id;
    st.db.write(move |tx| Ok(tx.execute("DELETE FROM anilist WHERE user_id = ?1", [uid])?)).await?;
    Ok(Json(json!({ "connected": false })))
}

#[derive(Deserialize)]
pub struct SearchQ {
    q: String,
}

/// For "Change match": AniList results with how well each fits.
pub async fn search(State(st): State<Arc<AppState>>, _dev: Device, Query(q): Query<SearchQ>) -> Result<Json<Value>, ApiError> {
    let r = search_media(&st, &q.q).await?;
    Ok(Json(json!({ "results": r.iter().map(|m| candidate(m, best_score(&q.q, m))).collect::<Vec<_>>() })))
}

#[cfg(test)]
mod tests {
    #[test]
    fn sim() {
        assert!(super::similarity("One-Punch Man", "One Punch-Man") > 0.99);
        assert!(super::similarity("Berserk", "Berserk: The Prototype") < 0.9);
    }
}
