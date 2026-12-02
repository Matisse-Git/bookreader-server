use anyhow::Result;
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags, Transaction};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// SQLite in WAL mode: one writer, a small pool of readers. Calls run on the blocking pool.
pub struct Db {
    path: PathBuf,
    writer: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v INTEGER NOT NULL);
INSERT OR IGNORE INTO meta VALUES('seq', 0);
INSERT OR IGNORE INTO meta VALUES('schema', 1);

CREATE TABLE IF NOT EXISTS users(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, pw TEXT NOT NULL, created INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS devices(
  id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL,
  key_hash TEXT UNIQUE NOT NULL, created INTEGER NOT NULL, last_seen INTEGER, last_addr TEXT,
  revoked INTEGER NOT NULL DEFAULT 0);

CREATE TABLE IF NOT EXISTS web_sessions(token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL, expires INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS libraries(
  id INTEGER PRIMARY KEY, name TEXT UNIQUE NOT NULL, path TEXT NOT NULL,
  deleted INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL DEFAULT 0);

CREATE TABLE IF NOT EXISTS series(
  id INTEGER PRIMARY KEY, library_id INTEGER NOT NULL, folder TEXT UNIQUE NOT NULL, name TEXT NOT NULL,
  comic_series TEXT, title_override TEXT, kind TEXT NOT NULL DEFAULT 'manga', merged_into INTEGER,
  hidden INTEGER NOT NULL DEFAULT 0, hidden_by TEXT, hidden_at INTEGER,
  deleted INTEGER NOT NULL DEFAULT 0, deleted_from_app INTEGER NOT NULL DEFAULT 0,
  anilist_id INTEGER, anilist_json TEXT, match_state TEXT NOT NULL DEFAULT 'pending', match_candidates TEXT,
  added INTEGER NOT NULL, updated INTEGER NOT NULL, seq INTEGER NOT NULL DEFAULT 0);

CREATE TABLE IF NOT EXISTS volumes(
  id INTEGER PRIMARY KEY, series_id INTEGER NOT NULL, path TEXT UNIQUE NOT NULL, name TEXT NOT NULL,
  format TEXT NOT NULL, number REAL, number_override REAL, issue_year INTEGER, issue_number INTEGER,
  title TEXT, pages TEXT NOT NULL DEFAULT '[]', page_count INTEGER NOT NULL DEFAULT 0,
  size INTEGER NOT NULL DEFAULT 0, mtime INTEGER NOT NULL DEFAULT 0, added INTEGER NOT NULL,
  deleted INTEGER NOT NULL DEFAULT 0, error TEXT, seq INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS volumes_series ON volumes(series_id);

CREATE TABLE IF NOT EXISTS progress(
  user_id INTEGER NOT NULL, volume_id INTEGER NOT NULL, page INTEGER NOT NULL, page_count INTEGER NOT NULL,
  finished INTEGER NOT NULL DEFAULT 0, updated INTEGER NOT NULL, device TEXT, seq INTEGER NOT NULL,
  PRIMARY KEY(user_id, volume_id));

CREATE TABLE IF NOT EXISTS series_state(
  user_id INTEGER NOT NULL, series_id INTEGER NOT NULL, status TEXT, score REAL, reading_mode TEXT,
  updated INTEGER NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY(user_id, series_id));

CREATE TABLE IF NOT EXISTS bookmarks(
  id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, volume_id INTEGER NOT NULL, page INTEGER NOT NULL,
  note TEXT, created INTEGER NOT NULL, updated INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS collections(
  id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, name TEXT NOT NULL, series TEXT NOT NULL DEFAULT '[]',
  updated INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS sessions(
  id TEXT PRIMARY KEY, user_id INTEGER NOT NULL, volume_id INTEGER NOT NULL, device TEXT,
  started INTEGER NOT NULL, ended INTEGER NOT NULL, pages INTEGER NOT NULL DEFAULT 0, seq INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS anilist(
  user_id INTEGER PRIMARY KEY, token TEXT NOT NULL, viewer TEXT, viewer_id INTEGER,
  last_sync INTEGER, error TEXT, dirty INTEGER NOT NULL DEFAULT 1);

CREATE TABLE IF NOT EXISTS warnings(
  path TEXT PRIMARY KEY, kind TEXT NOT NULL, title TEXT NOT NULL, detail TEXT NOT NULL, created INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS anilist_hidden(
  user_id INTEGER NOT NULL, media_id INTEGER NOT NULL, hidden INTEGER NOT NULL, updated INTEGER NOT NULL,
  seq INTEGER NOT NULL, PRIMARY KEY(user_id, media_id));

CREATE TABLE IF NOT EXISTS edits(
  id INTEGER PRIMARY KEY, series_id INTEGER NOT NULL, summary TEXT NOT NULL, device TEXT, created INTEGER NOT NULL);
"#;

impl Db {
    pub fn open(path: &Path) -> Result<Arc<Db>> {
        let writer = Self::connect(path)?;
        writer.execute_batch(SCHEMA)?;
        Ok(Arc::new(Db { path: path.to_path_buf(), writer: Mutex::new(writer), readers: Mutex::new(Vec::new()) }))
    }

    fn connect(path: &Path) -> Result<Connection> {
        let c = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=OFF; PRAGMA busy_timeout=5000; PRAGMA cache_size=-16000;",
        )?;
        Ok(c)
    }

    /// Synchronous read on the current thread (call from blocking contexts).
    pub fn read_sync<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.readers.lock().pop();
        let conn = match conn {
            Some(c) => c,
            None => Self::connect(&self.path)?,
        };
        let out = f(&conn);
        let mut pool = self.readers.lock();
        if pool.len() < 8 {
            pool.push(conn);
        }
        out
    }

    /// Synchronous write in one transaction; `seq` gives the next change number on demand.
    pub fn write_sync<T>(&self, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let mut c = self.writer.lock();
        let tx = c.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    pub async fn read<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.read_sync(f)).await?
    }

    pub async fn write<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Transaction) -> Result<T> + Send + 'static) -> Result<T> {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.write_sync(f)).await?
    }

    /// Copies the live database to `dest` with SQLite's online backup.
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        let c = self.writer.lock();
        let mut out = Connection::open(dest)?;
        let b = rusqlite::backup::Backup::new(&c, &mut out)?;
        b.run_to_completion(256, std::time::Duration::from_millis(5), None)?;
        Ok(())
    }
}

/// Every change to synced rows takes the next number; clients ask for "everything after N".
pub fn next_seq(tx: &Transaction) -> Result<i64> {
    Ok(tx.query_row("UPDATE meta SET v = v + 1 WHERE k = 'seq' RETURNING v", [], |r| r.get(0))?)
}

pub fn current_seq(c: &Connection) -> Result<i64> {
    Ok(c.query_row("SELECT v FROM meta WHERE k = 'seq'", [], |r| r.get(0))?)
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
