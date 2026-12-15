use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use arboard::Clipboard;
use rusqlite::{Connection, params};

#[derive(Debug, Clone)]
pub struct ClipboardEntry {
    pub id: i64,
    pub preview: String,
    pub text_length: usize,
    pub captured_at: i64,
    pub pinned: bool,
}

pub struct ClipboardStore {
    connection: Connection,
}

impl ClipboardStore {
    pub fn platform_database_path() -> Result<PathBuf> {
        let data_dir = dirs::data_local_dir()
            .context("Unable to locate the platform local data directory")?;
        Ok(data_dir.join("NewTools3000").join("clipboard.db"))
    }

    pub fn open_existing_platform() -> Result<Option<Self>> {
        let path = Self::platform_database_path()?;
        if !path.is_file() {
            return Ok(None);
        }
        Self::open(path).map(Some)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Unable to create {}", parent.display()))?;
        }
        let connection = Connection::open(path)
            .with_context(|| format!("Unable to open clipboard database {}", path.display()))?;
        connection.busy_timeout(Duration::from_secs(3))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS clipboard_entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 content_hash TEXT NOT NULL UNIQUE,
                 text TEXT NOT NULL,
                 captured_at INTEGER NOT NULL,
                 pinned INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_clipboard_entries_recent
                 ON clipboard_entries(pinned DESC, captured_at DESC);"
        )?;
        Ok(Self { connection })
    }

    pub fn add_text(&self, text: &str) -> Result<bool> {
        if text.trim().is_empty() {
            return Ok(false);
        }
        if text.len() > 1_048_576 {
            bail!("Clipboard text exceeds the 1 MiB history limit");
        }
        let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        let captured_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let changed = self.connection.execute(
            "INSERT INTO clipboard_entries(content_hash, text, captured_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(content_hash) DO UPDATE SET captured_at = excluded.captured_at",
            params![hash, text, captured_at],
        )?;
        self.connection.execute(
            "DELETE FROM clipboard_entries
             WHERE pinned = 0 AND id NOT IN (
                 SELECT id FROM clipboard_entries WHERE pinned = 0
                 ORDER BY captured_at DESC, id DESC LIMIT 500
             )",
            [],
        )?;
        Ok(changed > 0)
    }

    pub fn list(&self, limit: usize) -> Result<Vec<ClipboardEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT id, substr(text, 1, 256), length(text), captured_at, pinned
             FROM clipboard_entries
             ORDER BY pinned DESC, captured_at DESC
             LIMIT ?1"
        )?;
        let rows = statement.query_map([limit.min(500) as i64], |row| {
            Ok(ClipboardEntry {
                id: row.get(0)?,
                preview: row.get(1)?,
                text_length: row.get::<_, i64>(2)? as usize,
                captured_at: row.get(3)?,
                pinned: row.get::<_, i64>(4)? != 0,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>().context("Unable to read clipboard history")
    }


    pub fn get_text(&self, id: i64) -> Result<String> {
        self.connection.query_row(
            "SELECT text FROM clipboard_entries WHERE id = ?1",
            [id],
            |row| row.get(0),
        ).context("Clipboard entry no longer exists")
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        self.connection.execute(
            "UPDATE clipboard_entries SET pinned = ?1 WHERE id = ?2",
            params![if pinned { 1_i64 } else { 0_i64 }, id],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.connection.execute("DELETE FROM clipboard_entries WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn clear_unpinned(&self) -> Result<usize> {
        Ok(self.connection.execute("DELETE FROM clipboard_entries WHERE pinned = 0", [])?)
    }
}

pub fn get_clipboard_text() -> Result<String> {
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.get_text().context("Unable to read text from the system clipboard")
}

pub fn get_clipboard_text() -> Result<String> {
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.get_text().context("Unable to read text from the system clipboard")
}

pub fn set_clipboard_text(text: &str) -> Result<()> {
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.set_text(text.to_owned()).context("Unable to write to the system clipboard")
}

pub fn watch_clipboard(
    database_path: PathBuf,
    is_cancelled: impl FnMut() -> bool,
) -> Result<()> {
    watch_clipboard_with_callback(database_path, is_cancelled, || {})
}

pub fn watch_clipboard_with_callback(
    database_path: PathBuf,
    mut is_cancelled: impl FnMut() -> bool,
    mut on_capture: impl FnMut(),
) -> Result<()> {
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    let store = ClipboardStore::open(database_path)?;
    let mut last_hash: Option<String> = None;

    while !is_cancelled() {
        if let Ok(text) = clipboard.get_text() {
            if !text.trim().is_empty() {
                let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
                if last_hash.as_deref() != Some(hash.as_str()) {
                    if store.add_text(&text)? {
                        on_capture();
                    }
                    last_hash = Some(hash);
                }
            }
        }
        thread::sleep(Duration::from_millis(350));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_and_deduplicates_text() {
        let directory = tempfile::tempdir().unwrap();
        let store = ClipboardStore::open(directory.path().join("history.db")).unwrap();
        assert!(store.add_text("hello").unwrap());
        assert!(store.add_text("hello").unwrap());
        let entries = store.list(20).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(store.get_text(entries[0].id).unwrap(), "hello");
    }

    #[test]
    fn supports_pinning_and_deleting() {
        let directory = tempfile::tempdir().unwrap();
        let store = ClipboardStore::open(directory.path().join("history.db")).unwrap();
        store.add_text("keep me").unwrap();
        let entry = store.list(1).unwrap().remove(0);
        store.set_pinned(entry.id, true).unwrap();
        assert!(store.list(1).unwrap()[0].pinned);
        store.delete(entry.id).unwrap();
        assert!(store.list(10).unwrap().is_empty());
    }

    #[test]
    fn clearing_unpinned_entries_preserves_pinned_entries() {
        let directory = tempfile::tempdir().unwrap();
        let store = ClipboardStore::open(directory.path().join("history.db")).unwrap();
        store.add_text("keep").unwrap();
        store.add_text("remove").unwrap();
        let entries = store.list(10).unwrap();
        let pinned_id = entries.iter().find(|entry| entry.preview == "keep").unwrap().id;
        store.set_pinned(pinned_id, true).unwrap();
        assert_eq!(store.clear_unpinned().unwrap(), 1);
        let remaining = store.list(10).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, pinned_id);
        assert!(remaining[0].pinned);
    }

    #[test]
    fn ignores_empty_text() {
        let directory = tempfile::tempdir().unwrap();
        let store = ClipboardStore::open(directory.path().join("history.db")).unwrap();
        assert!(!store.add_text("  ").unwrap());
        assert!(store.list(10).unwrap().is_empty());
    }
}
