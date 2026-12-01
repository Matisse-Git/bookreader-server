//! Looks for a newer release on GitHub every 6 hours; the status page can install it in place.
use crate::config::{REPO, VERSION};
use crate::state::{AppState, UpdateInfo};
use anyhow::{bail, Context, Result};
use futures::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

fn parse_ver(s: &str) -> Vec<u64> {
    s.trim_start_matches('v').split(['.', '-']).take(3).map(|p| p.parse().unwrap_or(0)).collect()
}

pub fn newer(remote: &str, local: &str) -> bool {
    parse_ver(remote) > parse_ver(local)
}

pub async fn check(st: &Arc<AppState>) -> Result<()> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let res = st.http.get(&url).header("Accept", "application/vnd.github+json").send().await?;
    if res.status().as_u16() == 404 {
        return Ok(()); // no release yet
    }
    let rel: Value = res.error_for_status()?.json().await?;
    let tag = rel["tag_name"].as_str().unwrap_or("");
    if !newer(tag, VERSION) {
        let mut u = st.update.lock();
        if u.as_ref().is_some_and(|x| !x.installing) {
            *u = None;
        }
        return Ok(());
    }
    let asset = rel["assets"]
        .as_array()
        .and_then(|a| {
            a.iter().find(|x| {
                let n = x["name"].as_str().unwrap_or("");
                n.starts_with("BookReaderServerSetup") && n.ends_with(".exe")
            })
        })
        .context("the release has no installer")?;
    let info = UpdateInfo {
        version: tag.trim_start_matches('v').to_string(),
        notes: rel["body"].as_str().unwrap_or("").chars().take(4000).collect(),
        url: rel["html_url"].as_str().unwrap_or("").to_string(),
        asset: asset["browser_download_url"].as_str().unwrap_or("").to_string(),
        digest: asset["digest"].as_str().map(String::from),
        installing: false,
        progress: None,
        error: None,
    };
    let mut u = st.update.lock();
    if u.as_ref().is_none_or(|x| !x.installing) {
        *u = Some(info);
    }
    Ok(())
}

pub async fn run(st: Arc<AppState>) {
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        if let Err(e) = check(&st).await {
            tracing::info!("update check failed: {e:#}");
        }
        tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    }
}

async fn download(st: &Arc<AppState>, info: &UpdateInfo) -> Result<std::path::PathBuf> {
    if !info.asset.starts_with(&format!("https://github.com/{REPO}/releases/download/")) {
        bail!("unexpected download address");
    }
    let dir = st.paths.updates();
    std::fs::create_dir_all(&dir)?;
    let dest = dir.join(format!("BookReaderServerSetup-{}.exe", info.version));
    let res = st.http.get(&info.asset).timeout(Duration::from_secs(1800)).send().await?.error_for_status()?;
    let total = res.content_length().unwrap_or(0);
    let mut file = tokio::fs::File::create(&dest).await?;
    let mut hasher = Sha256::new();
    let mut got = 0u64;
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        got += chunk.len() as u64;
        if total > 0 {
            if let Some(u) = st.update.lock().as_mut() {
                u.progress = Some(((got * 100) / total).min(100) as u8);
            }
        }
    }
    file.flush().await?;
    drop(file);
    if let Some(d) = info.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(d) {
            let _ = std::fs::remove_file(&dest);
            bail!("the download was damaged; try again");
        }
    }
    Ok(dest)
}

/// Downloads the installer and runs it silently. It stops this service, replaces the files and starts it again.
pub async fn install(st: Arc<AppState>) {
    let Some(info) = st.update.lock().clone() else { return };
    let result = async {
        let exe = download(&st, &info).await?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-", "/UPDATE=1"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB
            cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0100_0000);
        }
        cmd.spawn().with_context(|| format!("starting {}", exe.display()))?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        tracing::warn!("update failed: {e:#}");
        if let Some(u) = st.update.lock().as_mut() {
            u.installing = false;
            u.progress = None;
            u.error = Some(format!("{e:#}"));
        }
    } else {
        tracing::info!("installing {}; the server restarts in a moment", info.version);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::newer("v0.2.0", "0.1.9"));
        assert!(super::newer("v0.1.10", "0.1.9"));
        assert!(!super::newer("v0.1.0", "0.1.0"));
    }
}
