//! A copy of the database every day; the last 7 are kept in Backups.
use crate::db::now_ms;
use crate::state::AppState;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const KEEP: usize = 7;

pub fn backup_once(st: &Arc<AppState>) -> Result<PathBuf> {
    let dir = st.paths.backups();
    std::fs::create_dir_all(&dir)?;
    let name = format!("bookreader-{}.db", chrono::Local::now().format("%Y-%m-%d"));
    let dest = dir.join(&name);
    let tmp = dir.join(format!("{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    st.db.backup_to(&tmp)?;
    std::fs::rename(&tmp, &dest)?;
    let now = now_ms();
    st.db.write_sync(|tx| Ok(tx.execute("INSERT OR REPLACE INTO meta(k, v) VALUES ('last_backup', ?1)", [now])?))?;
    // keep the newest few
    let mut all: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("bookreader-") && n.ends_with(".db")))
        .collect();
    all.sort();
    while all.len() > KEEP {
        let _ = std::fs::remove_file(all.remove(0));
    }
    tracing::info!("database backed up to {}", dest.display());
    Ok(dest)
}

pub async fn run(st: Arc<AppState>) {
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        let last: Option<i64> = st
            .db
            .read(|c| {
                use rusqlite::OptionalExtension;
                Ok(c.query_row("SELECT v FROM meta WHERE k = 'last_backup'", [], |r| r.get(0)).optional()?)
            })
            .await
            .ok()
            .flatten();
        if last.is_none_or(|t| now_ms() - t > 23 * 3_600_000) {
            let s = st.clone();
            match tokio::task::spawn_blocking(move || backup_once(&s)).await {
                Ok(Err(e)) => tracing::warn!("backup failed: {e:#}"),
                Err(e) => tracing::warn!("backup crashed: {e}"),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}
