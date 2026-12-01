//! Watches the book folder so new series and volumes show up in the apps within seconds.
use crate::state::AppState;
use notify::RecursiveMode;
use notify_debouncer_full::{new_debouncer, DebounceEventResult};
use std::sync::Arc;
use std::time::Duration;

pub async fn run(st: Arc<AppState>) {
    let mut watching: Option<(std::path::PathBuf, notify_debouncer_full::Debouncer<notify::RecommendedWatcher, notify_debouncer_full::RecommendedCache>)> = None;
    loop {
        let root = st.root();
        let current = watching.as_ref().map(|w| w.0.clone());
        let alive = root.is_dir();
        if current.as_ref() != Some(&root) || !alive {
            watching = None;
            if alive {
                let s = st.clone();
                let handler = move |res: DebounceEventResult| {
                    let Ok(events) = res else { return };
                    let relevant = events.iter().any(|e| {
                        !e.kind.is_access()
                            && e.paths.iter().any(|p| {
                                let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                                !n.ends_with(".uploading") && !n.starts_with('.') && !n.eq_ignore_ascii_case("thumbs.db") && !n.eq_ignore_ascii_case("desktop.ini")
                            })
                    });
                    if relevant {
                        s.scan_now.notify_one();
                    }
                };
                match new_debouncer(Duration::from_secs(3), None, handler) {
                    Ok(mut d) => match d.watch(&root, RecursiveMode::Recursive) {
                        Ok(()) => {
                            tracing::info!("watching {}", root.display());
                            watching = Some((root.clone(), d));
                        }
                        Err(e) => tracing::warn!("can’t watch {}: {e}", root.display()),
                    },
                    Err(e) => tracing::warn!("folder watcher failed: {e}"),
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}
