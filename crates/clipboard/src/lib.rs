use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use image::{DynamicImage, ImageBuffer, ImageFormat, Rgba};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use arboard::{Clipboard, ImageData};
use rusqlite::{Connection, params};

const MAX_TEXT_BYTES: usize = 1_048_576;
const MAX_HTML_BYTES: usize = 2_097_152;
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_FILE_ITEMS: usize = 256;
const MAX_HISTORY_ITEMS: usize = 500;

static SYSTEM_CLIPBOARD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn lock_system_clipboard() -> MutexGuard<'static, ()> {
    SYSTEM_CLIPBOARD_LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardKind {
    Text,
    RichText,
    Image,
    Files,
}

impl ClipboardKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::RichText => "rich_text",
            Self::Image => "image",
            Self::Files => "files",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "rich_text" => Self::RichText,
            "image" => Self::Image,
            "files" => Self::Files,
            _ => Self::Text,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::RichText => "富文本",
            Self::Image => "图片",
            Self::Files => "文件",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClipboardEntry {
    pub id: i64,
    pub kind: ClipboardKind,
    pub preview: String,
    pub text_length: usize,
    pub captured_at: i64,
    pub pinned: bool,
    pub favorite: bool,
    pub group_id: Option<i64>,
    pub thumbnail_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ClipboardGroup {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ClipboardCaptureOptions {
    pub rich_text: bool,
    pub images: bool,
    pub files: bool,
}

enum ClipboardPayload {
    Text(String),
    RichText { text: String, html: String },
    Image { width: usize, height: usize, rgba: Vec<u8> },
    Files(Vec<PathBuf>),
}

impl ClipboardPayload {
    fn fingerprint(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        match self {
            Self::Text(text) => {
                hasher.update(b"text\0");
                hasher.update(text.as_bytes());
            }
            Self::RichText { text, html } => {
                hasher.update(b"rich_text\0");
                hasher.update(text.as_bytes());
                hasher.update(html.as_bytes());
            }
            Self::Image { width, height, rgba } => {
                hasher.update(b"image\0");
                hasher.update(&width.to_le_bytes());
                hasher.update(&height.to_le_bytes());
                hasher.update(rgba);
            }
            Self::Files(paths) => {
                hasher.update(b"files\0");
                for path in paths {
                    hasher.update(path.to_string_lossy().as_bytes());
                    hasher.update(b"\0");
                }
            }
        }
        hasher.finalize().to_hex().to_string()
    }
}

pub struct ClipboardStore {
    connection: Connection,
    preview_directory: PathBuf,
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
        let preview_directory = path.parent().unwrap_or_else(|| Path::new("."))
            .join("clipboard-previews");
        connection.busy_timeout(Duration::from_secs(3))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS clipboard_groups (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL UNIQUE,
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS clipboard_entries (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 content_hash TEXT NOT NULL UNIQUE,
                 text TEXT NOT NULL,
                 captured_at INTEGER NOT NULL,
                 pinned INTEGER NOT NULL DEFAULT 0
             );",
        )?;

        // Additive migrations preserve the original text-history database.
        for (column, definition) in [
            ("kind", "TEXT NOT NULL DEFAULT 'text'"),
            ("html", "TEXT"),
            ("image_rgba", "BLOB"),
            ("image_width", "INTEGER"),
            ("image_height", "INTEGER"),
            ("file_paths_json", "TEXT"),
            ("favorite", "INTEGER NOT NULL DEFAULT 0"),
            ("group_id", "INTEGER REFERENCES clipboard_groups(id) ON DELETE SET NULL"),
        ] {
            let exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('clipboard_entries') WHERE name = ?1)",
                [column],
                |row| row.get(0),
            )?;
            if !exists {
                connection.execute(
                    &format!("ALTER TABLE clipboard_entries ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        // The old text-only schema hashed raw text. Re-key those rows with
        // the typed fingerprint so copying an existing item refreshes it
        // instead of creating a second entry after the schema upgrade.
        {
            let mut statement = connection.prepare(
                "SELECT id, text, content_hash FROM clipboard_entries WHERE kind = 'text'",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
            })?;
            let legacy_rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            drop(statement);
            for (id, text, old_hash) in legacy_rows {
                let legacy_hash = blake3::hash(text.as_bytes()).to_hex().to_string();
                if old_hash == legacy_hash {
                    let typed_hash = ClipboardPayload::Text(text).fingerprint();
                    connection.execute(
                        "UPDATE clipboard_entries SET content_hash = ?1 WHERE id = ?2",
                        params![typed_hash, id],
                    )?;
                }
            }
        }
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_clipboard_entries_recent
                 ON clipboard_entries(pinned DESC, favorite DESC, captured_at DESC);
             CREATE INDEX IF NOT EXISTS idx_clipboard_entries_group
                 ON clipboard_entries(group_id, captured_at DESC);",
        )?;
        Ok(Self { connection, preview_directory })
    }

    fn insert_payload(&self, payload: ClipboardPayload) -> Result<bool> {
        let captured_at = now_unix()?;
        let hash = payload.fingerprint();
        let (kind, text, html, rgba, width, height, files) = match payload {
            ClipboardPayload::Text(text) => {
                if text.trim().is_empty() { return Ok(false); }
                if text.len() > MAX_TEXT_BYTES { bail!("Clipboard text exceeds the 1 MiB history limit"); }
                (ClipboardKind::Text, text, None, None, None, None, None)
            }
            ClipboardPayload::RichText { text, html } => {
                if text.trim().is_empty() && html.trim().is_empty() { return Ok(false); }
                if text.len() > MAX_TEXT_BYTES { bail!("Clipboard plain text exceeds the 1 MiB history limit"); }
                if html.len() > MAX_HTML_BYTES { bail!("Clipboard HTML exceeds the 2 MiB history limit"); }
                (ClipboardKind::RichText, text, Some(html), None, None, None, None)
            }
            ClipboardPayload::Image { width, height, rgba } => {
                validate_image(width, height, &rgba)?;
                let preview = format!("图片 · {width} × {height}");
                (ClipboardKind::Image, preview, None, Some(rgba), Some(width as i64), Some(height as i64), None)
            }
            ClipboardPayload::Files(paths) => {
                validate_file_list(&paths)?;
                let text = paths.iter().map(|path| path.to_string_lossy()).collect::<Vec<_>>().join("\n");
                let json = serde_json::to_string(&paths)?;
                (ClipboardKind::Files, text, None, None, None, None, Some(json))
            }
        };
        let changed = self.connection.execute(
            "INSERT INTO clipboard_entries
                (content_hash, text, captured_at, kind, html, image_rgba, image_width, image_height, file_paths_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(content_hash) DO UPDATE SET captured_at = excluded.captured_at",
            params![hash, text, captured_at, kind.as_str(), html, rgba, width, height, files],
        )?;
        let removed = self.connection.execute(
            "DELETE FROM clipboard_entries
             WHERE pinned = 0 AND favorite = 0 AND id NOT IN (
                 SELECT id FROM clipboard_entries WHERE pinned = 0 AND favorite = 0
                 ORDER BY captured_at DESC, id DESC LIMIT 500
             )",
            [],
        )?;
        if removed > 0 { let _ = self.prune_image_thumbnails(); }
        Ok(changed > 0)
    }

    pub fn add_text(&self, text: &str) -> Result<bool> {
        self.insert_payload(ClipboardPayload::Text(text.to_owned()))
    }

    pub fn add_rich_text(&self, text: &str, html: &str) -> Result<bool> {
        self.insert_payload(ClipboardPayload::RichText { text: text.to_owned(), html: html.to_owned() })
    }

    pub fn add_image(&self, width: usize, height: usize, rgba: &[u8]) -> Result<bool> {
        self.insert_payload(ClipboardPayload::Image { width, height, rgba: rgba.to_vec() })
    }

    pub fn add_files(&self, paths: &[PathBuf]) -> Result<bool> {
        self.insert_payload(ClipboardPayload::Files(paths.to_vec()))
    }

    pub fn list(&self, limit: usize) -> Result<Vec<ClipboardEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT id, kind, substr(text, 1, 1024), length(text), captured_at, pinned, favorite, group_id
             FROM clipboard_entries
             ORDER BY pinned DESC, favorite DESC, captured_at DESC, id DESC
             LIMIT ?1"
        )?;
        let rows = statement.query_map([limit.min(MAX_HISTORY_ITEMS) as i64], |row| {
            let kind: String = row.get(1)?;
            Ok(ClipboardEntry {
                id: row.get(0)?,
                kind: ClipboardKind::parse(&kind),
                preview: row.get(2)?,
                text_length: row.get::<_, i64>(3)?.max(0) as usize,
                captured_at: row.get(4)?,
                pinned: row.get::<_, i64>(5)? != 0,
                favorite: row.get::<_, i64>(6)? != 0,
                group_id: row.get(7)?,
                thumbnail_path: None,
            })
        })?;
        let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>().context("Unable to read clipboard history")?;
        self.attach_image_thumbnails(&mut entries);
        Ok(entries)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<ClipboardEntry>> {
        if query.trim().is_empty() { return self.list(limit); }
        let pattern = format!("%{}%", escape_like(query.trim()));
        let mut statement = self.connection.prepare(
            "SELECT id, kind, substr(text, 1, 1024), length(text), captured_at, pinned, favorite, group_id
             FROM clipboard_entries WHERE text LIKE ?1 ESCAPE '\\'
             ORDER BY pinned DESC, favorite DESC, captured_at DESC, id DESC LIMIT ?2"
        )?;
        let rows = statement.query_map(params![pattern, limit.min(MAX_HISTORY_ITEMS) as i64], |row| {
            let kind: String = row.get(1)?;
            Ok(ClipboardEntry {
                id: row.get(0)?,
                kind: ClipboardKind::parse(&kind),
                preview: row.get(2)?,
                text_length: row.get::<_, i64>(3)?.max(0) as usize,
                captured_at: row.get(4)?,
                pinned: row.get::<_, i64>(5)? != 0,
                favorite: row.get::<_, i64>(6)? != 0,
                group_id: row.get(7)?,
                thumbnail_path: None,
            })
        })?;
        let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>().context("Unable to search clipboard history")?;
        self.attach_image_thumbnails(&mut entries);
        Ok(entries)
    }

    fn attach_image_thumbnails(&self, entries: &mut [ClipboardEntry]) {
        for entry in entries.iter_mut().filter(|entry| entry.kind == ClipboardKind::Image) {
            let path = self.preview_directory.join(format!("{}.png", entry.id));
            entry.thumbnail_path = path.is_file().then_some(path);
        }
    }

    /// Generate missing thumbnails outside the GPUI render path. Existing
    /// thumbnails are reused and malformed image records are skipped.
    pub fn generate_image_thumbnails(&self, limit: usize) -> Result<usize> {
        let mut statement = self.connection.prepare(
            "SELECT id FROM clipboard_entries WHERE kind = 'image' ORDER BY captured_at DESC, id DESC LIMIT ?1",
        )?;
        let ids = statement.query_map([limit.min(MAX_HISTORY_ITEMS) as i64], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        let mut generated = 0;
        for id in ids {
            if self.ensure_image_thumbnail(id).is_ok() { generated += 1; }
        }
        Ok(generated)
    }

    fn prune_image_thumbnails(&self) -> Result<()> {
        if !self.preview_directory.is_dir() { return Ok(()); }
        let mut statement = self.connection.prepare(
            "SELECT id FROM clipboard_entries WHERE kind = 'image'",
        )?;
        let ids = statement.query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        drop(statement);
        for item in std::fs::read_dir(&self.preview_directory)? {
            let item = item?;
            let path = item.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("png") { continue; }
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()).and_then(|stem| stem.parse::<i64>().ok()) else { continue; };
            if !ids.contains(&id) { let _ = std::fs::remove_file(path); }
        }
        Ok(())
    }

    fn ensure_image_thumbnail(&self, id: i64) -> Result<PathBuf> {
        std::fs::create_dir_all(&self.preview_directory)
            .with_context(|| format!("Unable to create {}", self.preview_directory.display()))?;
        let target = self.preview_directory.join(format!("{id}.png"));
        if target.is_file() { return Ok(target); }
        let image = self.get_image(id)?;
        let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(image.width as u32, image.height as u32, image.bytes.into_owned())
            .context("Stored clipboard image has an invalid pixel buffer")?;
        let thumbnail = image::imageops::thumbnail(&buffer, 192, 128);
        let mut encoded = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(thumbnail).write_to(&mut encoded, ImageFormat::Png)?;
        let temporary = self.preview_directory.join(format!(".{id}-{}.tmp", std::process::id()));
        std::fs::write(&temporary, encoded.into_inner())?;
        match std::fs::rename(&temporary, &target) {
            Ok(()) => Ok(target),
            Err(_error) if target.is_file() => { let _ = std::fs::remove_file(&temporary); Ok(target) }
            Err(error) => { let _ = std::fs::remove_file(&temporary); Err(error.into()) }
        }
    }

    pub fn get_text(&self, id: i64) -> Result<String> {
        self.connection.query_row("SELECT text FROM clipboard_entries WHERE id = ?1", [id], |row| row.get(0))
            .context("Clipboard entry no longer exists")
    }

    pub fn get_rich_text(&self, id: i64) -> Result<(String, String)> {
        self.connection.query_row(
            "SELECT text, html FROM clipboard_entries WHERE id = ?1 AND kind = 'rich_text'",
            [id],
            |row| Ok((row.get(0)?, row.get::<_, Option<String>>(1)?.unwrap_or_default())),
        ).context("Rich-text clipboard entry no longer exists")
    }

    pub fn get_image(&self, id: i64) -> Result<ImageData<'static>> {
        let (width, height, bytes): (i64, i64, Vec<u8>) = self.connection.query_row(
            "SELECT image_width, image_height, image_rgba FROM clipboard_entries WHERE id = ?1 AND kind = 'image'",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).context("Image clipboard entry no longer exists")?;
        let width = usize::try_from(width).context("Invalid stored image width")?;
        let height = usize::try_from(height).context("Invalid stored image height")?;
        validate_image(width, height, &bytes)?;
        Ok(ImageData { width, height, bytes: Cow::Owned(bytes) })
    }

    pub fn get_files(&self, id: i64) -> Result<Vec<PathBuf>> {
        let json: String = self.connection.query_row(
            "SELECT file_paths_json FROM clipboard_entries WHERE id = ?1 AND kind = 'files'",
            [id],
            |row| row.get(0),
        ).context("File-list clipboard entry no longer exists")?;
        let paths: Vec<PathBuf> = serde_json::from_str(&json).context("Stored file list is invalid")?;
        validate_file_list(&paths)?;
        Ok(paths)
    }

    pub fn copy_to_system_clipboard(&self, id: i64) -> Result<()> {
        let kind: String = self.connection.query_row(
            "SELECT kind FROM clipboard_entries WHERE id = ?1", [id], |row| row.get(0),
        ).context("Clipboard entry no longer exists")?;
        let _clipboard_guard = lock_system_clipboard();
        let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
        match ClipboardKind::parse(&kind) {
            ClipboardKind::Text => clipboard.set_text(self.get_text(id)?)?,
            ClipboardKind::RichText => {
                let (text, html) = self.get_rich_text(id)?;
                clipboard.set().html(html, Some(text))?;
            }
            ClipboardKind::Image => clipboard.set_image(self.get_image(id)?)?,
            ClipboardKind::Files => clipboard.set().file_list(&self.get_files(id)?)?,
        }
        Ok(())
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        self.connection.execute("UPDATE clipboard_entries SET pinned = ?1 WHERE id = ?2",
            params![if pinned { 1_i64 } else { 0_i64 }, id])?;
        Ok(())
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        self.connection.execute("UPDATE clipboard_entries SET favorite = ?1 WHERE id = ?2",
            params![if favorite { 1_i64 } else { 0_i64 }, id])?;
        Ok(())
    }

    pub fn create_group(&self, name: &str) -> Result<i64> {
        let name = name.trim();
        if name.is_empty() { bail!("Clipboard group name cannot be empty"); }
        if name.chars().count() > 48 { bail!("Clipboard group name cannot exceed 48 characters"); }
        self.connection.execute(
            "INSERT INTO clipboard_groups(name, created_at) VALUES (?1, ?2)",
            params![name, now_unix()?],
        ).context("Clipboard group already exists or could not be created")?;
        Ok(self.connection.last_insert_rowid())
    }

    pub fn list_groups(&self) -> Result<Vec<ClipboardGroup>> {
        let mut statement = self.connection.prepare(
            "SELECT id, name, created_at FROM clipboard_groups ORDER BY name COLLATE NOCASE, id"
        )?;
        let rows = statement.query_map([], |row| Ok(ClipboardGroup {
            id: row.get(0)?, name: row.get(1)?, created_at: row.get(2)?,
        }))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().context("Unable to read clipboard groups")
    }

    pub fn rename_group(&self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 48 { bail!("Group name must contain 1 to 48 characters"); }
        let changed = self.connection.execute("UPDATE clipboard_groups SET name = ?1 WHERE id = ?2", params![name, id])?;
        if changed == 0 { bail!("Clipboard group no longer exists"); }
        Ok(())
    }

    pub fn delete_group(&self, id: i64) -> Result<()> {
        self.connection.execute("UPDATE clipboard_entries SET group_id = NULL WHERE group_id = ?1", [id])?;
        self.connection.execute("DELETE FROM clipboard_groups WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn assign_group(&self, entry_id: i64, group_id: Option<i64>) -> Result<()> {
        if let Some(group_id) = group_id {
            let exists: bool = self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM clipboard_groups WHERE id = ?1)", [group_id], |row| row.get(0),
            )?;
            if !exists { bail!("Clipboard group no longer exists"); }
        }
        let changed = self.connection.execute(
            "UPDATE clipboard_entries SET group_id = ?1 WHERE id = ?2", params![group_id, entry_id],
        )?;
        if changed == 0 { bail!("Clipboard entry no longer exists"); }
        Ok(())
    }

    pub fn merge_text_entries(&self, ids: &[i64], separator: &str) -> Result<String> {
        if ids.is_empty() || ids.len() > 100 { bail!("Select between 1 and 100 clipboard entries to merge"); }
        if separator.len() > 1024 { bail!("Merge separator exceeds 1 KiB"); }
        let mut parts = Vec::with_capacity(ids.len());
        for id in ids {
            let (kind, text): (String, String) = self.connection.query_row(
                "SELECT kind, text FROM clipboard_entries WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).with_context(|| format!("Clipboard entry {id} no longer exists"))?;
            if !matches!(ClipboardKind::parse(&kind), ClipboardKind::Text | ClipboardKind::RichText) {
                bail!("Only text and rich-text entries can be merged");
            }
            parts.push(text);
        }
        let merged = parts.join(separator);
        if merged.len() > MAX_TEXT_BYTES { bail!("Merged clipboard text exceeds the 1 MiB limit"); }
        Ok(merged)
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.connection.execute("DELETE FROM clipboard_entries WHERE id = ?1", [id])?;
        let _ = std::fs::remove_file(self.preview_directory.join(format!("{id}.png")));
        Ok(())
    }

    pub fn clear_unpinned(&self) -> Result<usize> {
        let mut statement = self.connection.prepare("SELECT id FROM clipboard_entries WHERE pinned = 0 AND favorite = 0 AND kind = 'image'")?;
        let ids = statement.query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        let removed = self.connection.execute("DELETE FROM clipboard_entries WHERE pinned = 0 AND favorite = 0", [])?;
        for id in ids { let _ = std::fs::remove_file(self.preview_directory.join(format!("{id}.png"))); }
        Ok(removed)
    }
}

fn now_unix() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64)
}

fn validate_image(width: usize, height: usize, rgba: &[u8]) -> Result<()> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        bail!("Clipboard image dimensions are invalid");
    }
    let expected = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(4))
        .context("Clipboard image dimensions overflow")?;
    if expected != rgba.len() { bail!("Clipboard image pixel buffer has an invalid length"); }
    if expected > MAX_IMAGE_BYTES { bail!("Clipboard image exceeds the 64 MiB history limit"); }
    Ok(())
}

fn validate_file_list(paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() || paths.len() > MAX_FILE_ITEMS {
        bail!("Clipboard file list must contain between 1 and 256 paths");
    }
    if paths.iter().any(|path| path.as_os_str().is_empty() || path.to_string_lossy().len() > 4096) {
        bail!("Clipboard file list contains an invalid or oversized path");
    }
    Ok(())
}

fn escape_like(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

fn read_clipboard_payload(clipboard: &mut Clipboard, options: ClipboardCaptureOptions) -> Option<ClipboardPayload> {
    if options.files {
        if let Ok(paths) = clipboard.get().file_list() {
            if !paths.is_empty() { return Some(ClipboardPayload::Files(paths)); }
        }
    }
    if options.rich_text {
        if let Ok(html) = clipboard.get().html() {
            if !html.trim().is_empty() {
                let text = clipboard.get_text().unwrap_or_default();
                return Some(ClipboardPayload::RichText { text, html });
            }
        }
    }
    if options.images {
        if let Ok(image) = clipboard.get_image() {
            return Some(ClipboardPayload::Image {
                width: image.width,
                height: image.height,
                rgba: image.bytes.into_owned(),
            });
        }
    }
    clipboard.get_text().ok().map(ClipboardPayload::Text)
}

pub fn get_clipboard_text() -> Result<String> {
    let _clipboard_guard = lock_system_clipboard();
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.get_text().context("Unable to read text from the system clipboard")
}

pub fn set_clipboard_text(text: &str) -> Result<()> {
    let _clipboard_guard = lock_system_clipboard();
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.set_text(text.to_owned()).context("Unable to write to the system clipboard")
}

pub fn set_clipboard_html(html: &str, plain_text: &str) -> Result<()> {
    let _clipboard_guard = lock_system_clipboard();
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.set().html(html.to_owned(), Some(plain_text.to_owned()))
        .context("Unable to write rich text to the system clipboard")
}

pub fn set_clipboard_files(paths: &[PathBuf]) -> Result<()> {
    validate_file_list(paths)?;
    let _clipboard_guard = lock_system_clipboard();
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    clipboard.set().file_list(paths).context("Unable to write file paths to the system clipboard")
}

pub fn watch_clipboard(
    database_path: PathBuf,
    is_cancelled: impl FnMut() -> bool,
) -> Result<()> {
    watch_clipboard_with_options_and_callback(database_path, ClipboardCaptureOptions::default(), is_cancelled, || {})
}

pub fn watch_clipboard_with_callback(
    database_path: PathBuf,
    is_cancelled: impl FnMut() -> bool,
    on_capture: impl FnMut(),
) -> Result<()> {
    watch_clipboard_with_options_and_callback(database_path, ClipboardCaptureOptions::default(), is_cancelled, on_capture)
}

pub fn watch_clipboard_with_options_and_callback(
    database_path: PathBuf,
    options: ClipboardCaptureOptions,
    mut is_cancelled: impl FnMut() -> bool,
    mut on_capture: impl FnMut(),
) -> Result<()> {
    let mut clipboard = Clipboard::new().context("Unable to connect to the system clipboard")?;
    let store = ClipboardStore::open(database_path)?;
    let mut last_hash: Option<String> = None;

    while !is_cancelled() {
        let payload = {
            let _clipboard_guard = lock_system_clipboard();
            read_clipboard_payload(&mut clipboard, options)
        };
        if let Some(payload) = payload {
            let hash = payload.fingerprint();
            if last_hash.as_deref() != Some(hash.as_str()) {
                if matches!(store.insert_payload(payload), Ok(true)) {
                    on_capture();
                }
                // A malformed or over-limit clipboard item must not terminate
                // the watcher; the next clipboard change can still be captured.
                last_hash = Some(hash);
            }
        }
        thread::sleep(Duration::from_millis(350));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> (tempfile::TempDir, ClipboardStore) {
        let directory = tempfile::tempdir().unwrap();
        let store = ClipboardStore::open(directory.path().join("history.db")).unwrap();
        (directory, store)
    }

    #[test]
    fn stores_and_deduplicates_text() {
        let (_directory, store) = test_store();
        assert!(store.add_text("hello").unwrap());
        assert!(store.add_text("hello").unwrap());
        let entries = store.list(20).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(store.get_text(entries[0].id).unwrap(), "hello");
        assert_eq!(entries[0].kind, ClipboardKind::Text);
    }

    #[test]
    fn migrates_existing_text_history_without_losing_rows() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("old.db");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(
            "CREATE TABLE clipboard_entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_hash TEXT NOT NULL UNIQUE,
                text TEXT NOT NULL,
                captured_at INTEGER NOT NULL,
                pinned INTEGER NOT NULL DEFAULT 0
             );"
        ).unwrap();
        let legacy_hash = blake3::hash(b"legacy item").to_hex().to_string();
        connection.execute(
            "INSERT INTO clipboard_entries(content_hash, text, captured_at, pinned) VALUES (?1, 'legacy item', 123, 1)",
            [&legacy_hash],
        ).unwrap();
        drop(connection);
        let store = ClipboardStore::open(&path).unwrap();
        let entry = store.list(10).unwrap().remove(0);
        assert_eq!(entry.preview, "legacy item");
        assert!(entry.pinned);
        assert!(!entry.favorite);
        assert_eq!(entry.kind, ClipboardKind::Text);
        assert!(store.add_text("legacy item").unwrap());
        assert_eq!(store.list(10).unwrap().len(), 1);
    }

    #[test]
    fn stores_rich_text_and_file_lists() {
        let (_directory, store) = test_store();
        assert!(store.add_rich_text("Hello world", "<b>Hello</b> world").unwrap());
        let entry = store.list(1).unwrap().remove(0);
        assert_eq!(entry.kind, ClipboardKind::RichText);
        assert_eq!(store.get_rich_text(entry.id).unwrap(), ("Hello world".into(), "<b>Hello</b> world".into()));

        let paths = vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")];
        assert!(store.add_files(&paths).unwrap());
        let files = store.list(1).unwrap().remove(0);
        assert_eq!(files.kind, ClipboardKind::Files);
        assert_eq!(store.get_files(files.id).unwrap(), paths);
    }

    #[test]
    fn stores_images_with_dimension_and_size_validation() {
        let (_directory, store) = test_store();
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255];
        assert!(store.add_image(2, 1, &rgba).unwrap());
        let entry = store.list(1).unwrap().remove(0);
        assert_eq!(entry.kind, ClipboardKind::Image);
        let image = store.get_image(entry.id).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.bytes.as_ref(), rgba.as_slice());
        assert!(store.add_image(2, 2, &rgba).is_err());
        assert!(store.add_image(0, 1, &[]).is_err());
    }

    #[test]
    fn favorites_groups_and_group_deletion_work() {
        let (_directory, store) = test_store();
        store.add_text("grouped").unwrap();
        let entry = store.list(1).unwrap().remove(0);
        let group_id = store.create_group("Work").unwrap();
        store.assign_group(entry.id, Some(group_id)).unwrap();
        store.set_favorite(entry.id, true).unwrap();
        let updated = store.list(1).unwrap().remove(0);
        assert!(updated.favorite);
        assert_eq!(updated.group_id, Some(group_id));
        assert_eq!(store.list_groups().unwrap()[0].name, "Work");
        store.delete_group(group_id).unwrap();
        assert_eq!(store.list(1).unwrap()[0].group_id, None);
    }

    #[test]
    fn merge_text_entries_preserves_order_and_rejects_non_text() {
        let (_directory, store) = test_store();
        store.add_text("first").unwrap();
        let first = store.list(1).unwrap()[0].id;
        store.add_rich_text("second", "<b>second</b>").unwrap();
        let second = store.list(1).unwrap()[0].id;
        assert_eq!(store.merge_text_entries(&[first, second], "\n\n").unwrap(), "first\n\nsecond");
        store.add_files(&[PathBuf::from("/tmp/a")]).unwrap();
        let files = store.list(1).unwrap()[0].id;
        assert!(store.merge_text_entries(&[files], "\n").is_err());
    }

    #[test]
    fn image_history_generates_a_local_png_thumbnail() {
        let (_directory, store) = test_store();
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255];
        store.add_image(2, 1, &rgba).unwrap();
        assert!(store.list(1).unwrap()[0].thumbnail_path.is_none());
        assert_eq!(store.generate_image_thumbnails(10).unwrap(), 1);
        let entry = store.list(1).unwrap().remove(0);
        let thumbnail = entry.thumbnail_path.expect("image entries should expose a thumbnail");
        assert!(thumbnail.is_file());
        let decoded = image::open(thumbnail).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (192, 128));
    }

    #[test]
    fn content_type_is_part_of_the_deduplication_fingerprint() {
        let (_directory, store) = test_store();
        store.add_text("same").unwrap();
        store.add_rich_text("same", "<b>same</b>").unwrap();
        let entries = store.list(10).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|entry| entry.kind == ClipboardKind::Text));
        assert!(entries.iter().any(|entry| entry.kind == ClipboardKind::RichText));
    }

    #[test]
    fn group_rename_validates_names_and_preserves_assignments() {
        let (_directory, store) = test_store();
        store.add_text("item").unwrap();
        let entry_id = store.list(1).unwrap()[0].id;
        let group_id = store.create_group("Initial").unwrap();
        store.assign_group(entry_id, Some(group_id)).unwrap();
        store.rename_group(group_id, "Renamed").unwrap();
        assert_eq!(store.list_groups().unwrap()[0].name, "Renamed");
        assert!(store.rename_group(group_id, " ").is_err());
        assert!(store.rename_group(group_id, &"x".repeat(49)).is_err());
        store.rename_group(group_id, &"x".repeat(48)).unwrap();

        let other_group_id = store.create_group("Other").unwrap();
        assert!(store.rename_group(group_id, "Other").is_err());
        assert!(store.rename_group(i64::MAX, "Missing").is_err());
        assert_eq!(store.list(1).unwrap()[0].group_id, Some(group_id));
        assert_eq!(store.list_groups().unwrap().iter().find(|group| group.id == other_group_id).unwrap().name, "Other");
    }

    #[test]
    fn extra_content_capture_is_disabled_by_default() {
        let options = ClipboardCaptureOptions::default();
        assert!(!options.rich_text);
        assert!(!options.images);
        assert!(!options.files);
    }

    #[test]
    fn clear_unpinned_preserves_pinned_and_favorite_entries() {
        let (_directory, store) = test_store();
        store.add_text("keep pinned").unwrap();
        let pinned = store.list(1).unwrap()[0].id;
        store.set_pinned(pinned, true).unwrap();
        store.add_text("keep favorite").unwrap();
        let favorite = store.list(10).unwrap().into_iter()
            .find(|entry| entry.preview == "keep favorite")
            .expect("favorite entry should be present")
            .id;
        store.set_favorite(favorite, true).unwrap();
        store.add_text("remove").unwrap();
        assert_eq!(store.clear_unpinned().unwrap(), 1);
        let remaining = store.list(10).unwrap();
        assert_eq!(remaining.len(), 2);
    }

    #[test]
    fn search_escapes_like_wildcards() {
        let (_directory, store) = test_store();
        store.add_text("100% ready").unwrap();
        store.add_text("1000 ready").unwrap();
        assert_eq!(store.search("100%", 10).unwrap().len(), 1);
    }

    #[test]
    fn rejects_oversized_and_invalid_payloads() {
        let (_directory, store) = test_store();
        assert!(!store.add_text("  ").unwrap());
        assert!(store.add_text(&"x".repeat(MAX_TEXT_BYTES + 1)).is_err());
        assert!(store.add_rich_text("x", &"h".repeat(MAX_HTML_BYTES + 1)).is_err());
        assert!(store.add_files(&[]).is_err());
        assert!(store.merge_text_entries(&[], "\n").is_err());
    }
}
