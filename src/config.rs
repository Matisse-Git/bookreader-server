use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_PORT: u16 = 7878;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO: &str = "Matisse-Git/bookreader-server";

/// Where the server keeps its own data (database, backups, caches, logs). Never inside the book folder.
#[derive(Clone, Debug)]
pub struct Paths {
    pub data: PathBuf,
}

impl Paths {
    pub fn new(data: PathBuf) -> Self {
        Paths { data }
    }
    pub fn default_data() -> PathBuf {
        let base = std::env::var_os("PROGRAMDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\ProgramData"));
        base.join("BookReader Server")
    }
    pub fn config(&self) -> PathBuf {
        self.data.join("config.json")
    }
    pub fn db(&self) -> PathBuf {
        self.data.join("bookreader.db")
    }
    pub fn backups(&self) -> PathBuf {
        self.data.join("Backups")
    }
    pub fn logs(&self) -> PathBuf {
        self.data.join("Logs")
    }
    pub fn cache(&self) -> PathBuf {
        self.data.join("Cache")
    }
    pub fn covers(&self) -> PathBuf {
        self.cache().join("covers")
    }
    pub fn extract(&self) -> PathBuf {
        self.cache().join("extract")
    }
    pub fn pdf(&self) -> PathBuf {
        self.cache().join("pdf")
    }
    pub fn updates(&self) -> PathBuf {
        self.data.join("Updates")
    }
    pub fn ensure(&self) -> Result<()> {
        for d in [self.data.clone(), self.backups(), self.logs(), self.covers(), self.extract(), self.pdf(), self.updates()] {
            std::fs::create_dir_all(&d).with_context(|| format!("creating {}", d.display()))?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The book folder: every folder inside it is a library.
    pub root: PathBuf,
    pub port: u16,
    /// Stable id so the app recognises this server whatever address it is reached at.
    pub server_id: String,
    /// Shown in the app and on the status page; the computer name by default.
    pub name: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            root: PathBuf::from("D:\\BookServer"),
            port: DEFAULT_PORT,
            server_id: uuid::Uuid::new_v4().to_string(),
            name: hostname(),
        }
    }
}

impl Config {
    pub fn load_or_create(paths: &Paths) -> Result<Config> {
        let p = paths.config();
        if p.exists() {
            let text = std::fs::read_to_string(&p)?;
            let cfg: Config = serde_json::from_str(&text).with_context(|| format!("reading {}", p.display()))?;
            Ok(cfg)
        } else {
            let cfg = Config::default();
            cfg.save(paths)?;
            Ok(cfg)
        }
    }
    pub fn save(&self, paths: &Paths) -> Result<()> {
        std::fs::create_dir_all(&paths.data)?;
        let tmp = paths.config().with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, paths.config())?;
        Ok(())
    }
}

pub fn hostname() -> String {
    std::env::var("COMPUTERNAME").map(|s| s.to_lowercase()).unwrap_or_else(|_| "bookreader-server".into())
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."))
}
