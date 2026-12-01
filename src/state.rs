use crate::config::{Config, Paths};
use crate::db::Db;
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{broadcast, Notify};

pub type ZipHandle = Arc<Mutex<zip::ZipArchive<BufReader<File>>>>;

/// Pushed to apps over /api/v1/events and to the status page.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Event {
    /// Library rows changed; fetch /api/v1/sync?since=<old seq>.
    Library { seq: i64 },
    /// Reading position changed on another device (for the "Go There" prompt).
    Progress { seq: i64, volume_id: i64, page: i64, page_count: i64, device: String, device_id: i64, user_id: i64 },
    /// Any other synced change (state, bookmarks, collections).
    Changed { seq: i64 },
    Scan { running: bool, done: usize, total: usize },
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ScanStatus {
    pub running: bool,
    pub library: String,
    pub done: usize,
    pub total: usize,
    pub last_finished: Option<i64>,
    pub last_duration_ms: Option<i64>,
    pub per_library: HashMap<String, (usize, usize)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Pairing {
    pub code: String,
    pub expires: i64,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub url: String,
    pub asset: String,
    pub digest: Option<String>,
    pub installing: bool,
    pub progress: Option<u8>,
    pub error: Option<String>,
}

pub struct AppState {
    pub cfg: RwLock<Config>,
    pub paths: Paths,
    pub db: Arc<Db>,
    pub events: broadcast::Sender<Event>,
    pub scan: Mutex<ScanStatus>,
    pub scan_now: Notify,
    pub pairing: Mutex<Option<Pairing>>,
    pub pair_failures: Mutex<Vec<i64>>,
    pub zips: Mutex<lru::LruCache<i64, ZipHandle>>,
    pub extracting: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    pub update: Mutex<Option<UpdateInfo>>,
    pub started: Instant,
    pub seen: Mutex<HashMap<i64, i64>>,
    pub anilist_now: Notify,
    pub http: reqwest::Client,
}

impl AppState {
    pub fn new(cfg: Config, paths: Paths, db: Arc<Db>) -> Arc<AppState> {
        let (tx, _) = broadcast::channel(256);
        Arc::new(AppState {
            cfg: RwLock::new(cfg),
            paths,
            db,
            events: tx,
            scan: Mutex::new(ScanStatus::default()),
            scan_now: Notify::new(),
            pairing: Mutex::new(None),
            pair_failures: Mutex::new(Vec::new()),
            zips: Mutex::new(lru::LruCache::new(NonZeroUsize::new(24).unwrap())),
            extracting: Mutex::new(HashMap::new()),
            update: Mutex::new(None),
            started: Instant::now(),
            seen: Mutex::new(HashMap::new()),
            anilist_now: Notify::new(),
            http: reqwest::Client::builder()
                .user_agent(concat!("BookReader-Server/", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("http client"),
        })
    }

    pub fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    pub fn root(&self) -> std::path::PathBuf {
        self.cfg.read().root.clone()
    }
}
