//! Persistent HTTP/HTTPS download engine.
//! Tasks are stored in SQLite and streamed to private partial files. A partial
//! file is retained on cancellation and atomically moved into place on success.

use std::{collections::HashSet, fs::{self, OpenOptions}, io::{Read, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use anyhow::{anyhow, bail, ensure, Context, Result};
use newtools_core::{CoreRuntime, TaskHandle};
use reqwest::blocking::Client;
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use url::Url;
use unicode_normalization::UnicodeNormalization;

mod segmented;
pub use segmented::SegmentDownloadOptions;

const BUFFER_SIZE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus { Queued, Downloading, Paused, Completed, Failed }

impl DownloadStatus {
    fn as_str(&self) -> &'static str {
        match self { Self::Queued => "queued", Self::Downloading => "downloading", Self::Paused => "paused", Self::Completed => "completed", Self::Failed => "failed" }
    }
    fn parse(value: &str) -> std::result::Result<Self, std::io::Error> {
        match value {
            "queued" => Ok(Self::Queued),
            "downloading" => Ok(Self::Downloading),
            "paused" => Ok(Self::Paused),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            _ => Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("Unknown download status: {value}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRecord {
    pub id: i64, pub url: String, pub file_name: String, pub destination: PathBuf,
    pub status: DownloadStatus, pub downloaded_bytes: u64, pub total_bytes: Option<u64>,
    pub error: Option<String>, pub created_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadProgress { pub downloaded_bytes: u64, pub total_bytes: Option<u64>, pub speed_bytes_per_sec: u64, pub eta_seconds: Option<u64> }

impl DownloadProgress {
    pub fn fraction(self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 { Some(1.0) } else { Some((self.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32) }
    }
}

#[derive(Clone, Debug)]
pub struct DownloadManager {
    database_path: PathBuf,
    client: Client,
    rate_limiter: Arc<Mutex<RateLimitState>>,
}

#[derive(Debug)]
struct RateLimitState {
    bytes_per_sec: Option<u64>,
    next_allowed: Instant,
}

impl RateLimitState {
    fn reserve_delay(&mut self, bytes: usize, now: Instant) -> Duration {
        let Some(limit) = self.bytes_per_sec else { return Duration::ZERO; };
        let slot = self.next_allowed.max(now);
        self.next_allowed = slot + Duration::from_secs_f64(bytes as f64 / limit as f64);
        slot.saturating_duration_since(now)
    }
}

impl DownloadManager {
    pub fn platform_database_path() -> Result<PathBuf> {
        let data_dir = dirs::data_local_dir().context("Unable to locate the platform local data directory")?;
        Ok(data_dir.join("NewTools3000").join("downloads.db"))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let database_path = path.as_ref().to_path_buf();
        if let Some(parent) = database_path.parent() { fs::create_dir_all(parent)?; }
        // reqwest's blocking client exposes a total request timeout rather than
        // a per-read timeout. Keep long-running downloads unbounded here; the
        // worker lease and cancellation checks govern task lifetime.
        let client = Client::builder().connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if redirect_allowed(attempt.previous(), attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .user_agent(concat!("NewTools3000/", env!("CARGO_PKG_VERSION"))).build()?;
        let manager = Self {
            database_path,
            client,
            rate_limiter: Arc::new(Mutex::new(RateLimitState { bytes_per_sec: None, next_allowed: Instant::now() })),
        };
        manager.connection()?.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS downloads (
               id INTEGER PRIMARY KEY AUTOINCREMENT, url TEXT NOT NULL, file_name TEXT NOT NULL,
               destination TEXT NOT NULL, status TEXT NOT NULL, downloaded_bytes INTEGER NOT NULL DEFAULT 0,
               total_bytes INTEGER, error TEXT, created_at INTEGER NOT NULL, lease_until INTEGER,
               lease_generation INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS idx_downloads_recent ON downloads(created_at DESC,id DESC);
             CREATE TABLE IF NOT EXISTS download_http_meta (
               download_id INTEGER PRIMARY KEY,total_bytes INTEGER,validator_name TEXT,validator_value TEXT
             );"
        )?;
        {
            let connection = manager.connection()?;
            let has_lease_column = {
                let mut statement = connection.prepare("PRAGMA table_info(downloads)")?;
                let columns = statement.query_map([], |row| row.get::<_, String>(1))?;
                columns.collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|name| name == "lease_until")
            };
            if !has_lease_column {
                connection.execute("ALTER TABLE downloads ADD COLUMN lease_until INTEGER", [])?;
            }
            let has_generation_column = {
                let mut statement = connection.prepare("PRAGMA table_info(downloads)")?;
                let columns = statement.query_map([], |row| row.get::<_, String>(1))?;
                columns.collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|name| name == "lease_generation")
            };
            if !has_generation_column {
                connection.execute("ALTER TABLE downloads ADD COLUMN lease_generation INTEGER NOT NULL DEFAULT 0", [])?;
            }
            // Legacy rows have no lease and are recovered once. Live tasks
            // owned by another manager keep their unexpired lease.
            let now = unix_time_seconds()?;
            connection.execute(
                "UPDATE downloads SET status='paused', lease_until=NULL, error=CASE WHEN error='Finalizing download' THEN error ELSE 'Interrupted download recovered after lease expiry' END WHERE status='downloading' AND (lease_until IS NULL OR lease_until < ?1)",
                [now],
            )?;
        }
        manager.recover_finalized_downloads()?;
        manager.cleanup_stale_artifacts()?;
        Ok(manager)
    }

    fn connection(&self) -> Result<Connection> {
        let connection = Connection::open(&self.database_path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        Ok(connection)
    }

    fn load_http_resume_validator(&self,id:i64)->Result<Option<HttpResumeValidator>>{
        let row:Option<(Option<i64>,Option<String>,Option<String>)>=self.connection()?.query_row(
            "SELECT total_bytes,validator_name,validator_value FROM download_http_meta WHERE download_id=?1",
            [id],
            |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional()?;
        Ok(row.and_then(|(total,name,value)|Some(HttpResumeValidator{
            total_bytes:total.map(|value|value.max(0) as u64),
            name:name?,
            value:value?,
        })))
    }

    fn save_http_resume_validator(&self,id:i64,total:Option<u64>,validator:Option<(&str,&str)>)->Result<()>{
        if let Some(total)=total {
            ensure!(total<=i64::MAX as u64,"Remote resource is too large for the download database");
        }
        let (name,value)=validator.map(|(name,value)|(Some(name),Some(value))).unwrap_or((None,None));
        self.connection()?.execute(
            "INSERT INTO download_http_meta(download_id,total_bytes,validator_name,validator_value) VALUES (?1,?2,?3,?4)
             ON CONFLICT(download_id) DO UPDATE SET total_bytes=excluded.total_bytes,validator_name=excluded.validator_name,validator_value=excluded.validator_value",
            params![id,total.map(|value|value as i64),name,value],
        )?;
        Ok(())
    }

    /// Remove only artifacts that are provably disposable after startup recovery.
    /// Merge backups for resumable tasks are deliberately retained: they may be
    /// the only copy of a pre-merge partial after a crash during replacement.
    fn cleanup_stale_artifacts(&self) -> Result<()> {
        let records = {
            let connection = self.connection()?;
            let mut statement = connection.prepare(
                "SELECT id,url,file_name,destination,status,downloaded_bytes,total_bytes,error,created_at FROM downloads"
            )?;
            let rows = statement.query_map([], map_record)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let connection = self.connection()?;
        let segment_table_exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='download_segment_meta')",
            [],
            |row| row.get(0),
        )?;

        for record in records {
            // Another manager may be actively writing this task's merge
            // staging file. Never clean artifacts owned by a live lease.
            if record.status == DownloadStatus::Downloading {
                continue;
            }
            let partial = partial_path(&record);
            // A .merge file is never a recovery source; merge writes are staged
            // there and the durable previous partial is held separately.
            let _ = fs::remove_file(partial.with_extension("merge"));

            if record.status == DownloadStatus::Completed {
                let _ = fs::remove_file(&partial);
                segmented::cleanup_segment_files(&record);
                connection.execute(
                    "DELETE FROM download_http_meta WHERE download_id=?1",
                    [record.id],
                )?;
                if segment_table_exists {
                    connection.execute(
                        "DELETE FROM download_segment_meta WHERE download_id=?1",
                        [record.id],
                    )?;
                }
            }
        }
        Ok(())
    }

    fn recover_finalized_downloads(&self) -> Result<()> {
        let ids = {
            let connection = self.connection()?;
            let mut statement = connection.prepare(
                "SELECT id FROM downloads WHERE status='paused' AND error='Finalizing download'"
            )?;
            let rows = statement.query_map([], |row| row.get::<_,i64>(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for id in ids {
            let Some(record)=self.get(id)? else { continue; };
            let partial=partial_path(&record);
            let destination_metadata=fs::metadata(&record.destination).ok();
            let expected=record.total_bytes;
            let destination_matches=expected.is_some_and(|total|
                record.downloaded_bytes==total
                    && destination_metadata.as_ref().is_some_and(|metadata|metadata.len()==total)
            );
            let partial_matches=if partial.exists() {
                files_equal(&partial,&record.destination).unwrap_or(false)
            } else { true };
            if destination_matches && partial_matches {
                self.set_state(id,DownloadStatus::Completed,record.downloaded_bytes,expected,None)?;
                if partial.exists() { let _=fs::remove_file(&partial); }
                segmented::cleanup_segment_files(&record);
            } else if destination_metadata.is_some() {
                self.set_state(
                    id,
                    DownloadStatus::Failed,
                    record.downloaded_bytes,
                    expected,
                    Some("Destination exists but does not match the interrupted finalization; partial data was retained".into()),
                )?;
            } else {
                self.set_state(
                    id,
                    DownloadStatus::Paused,
                    record.downloaded_bytes,
                    expected,
                    Some("Interrupted before finalization; partial data is available to resume".into()),
                )?;
            }
        }
        Ok(())
    }

    pub fn enqueue(&self, url: &str, directory: impl AsRef<Path>) -> Result<DownloadRecord> {
        let parsed = Url::parse(url).context("Invalid download URL")?;
        ensure!(matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some(), "Only absolute HTTP/HTTPS URLs are supported");
        let directory = directory.as_ref();
        ensure!(directory.is_dir(), "Download destination must be an existing directory");
        let file_name = safe_file_name(parsed.path_segments().and_then(Iterator::last).unwrap_or("download"));
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let destination = unique_destination(&transaction, directory, &file_name)?;
        let created_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
        transaction.execute("INSERT INTO downloads(url,file_name,destination,status,created_at) VALUES (?1,?2,?3,'queued',?4)",
            params![parsed.as_str(), file_name, destination.to_string_lossy(), created_at])?;
        let id = transaction.last_insert_rowid();
        transaction.commit()?;
        self.get(id)?.ok_or_else(|| anyhow!("Queued download disappeared"))
    }

    pub fn list(&self, limit: usize) -> Result<Vec<DownloadRecord>> {
        let connection = self.connection()?;
        let mut statement = connection.prepare("SELECT id,url,file_name,destination,status,downloaded_bytes,total_bytes,error,created_at FROM downloads ORDER BY created_at DESC,id DESC LIMIT ?1")?;
        let rows = statement.query_map([limit.min(1000) as i64], map_record)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().context("Unable to list downloads")
    }

    pub fn get(&self, id: i64) -> Result<Option<DownloadRecord>> {
        let connection = self.connection()?;
        connection.query_row("SELECT id,url,file_name,destination,status,downloaded_bytes,total_bytes,error,created_at FROM downloads WHERE id=?1", [id], map_record)
            .optional().context("Unable to load download")
    }

    pub fn delete(&self, id: i64, remove_partial: bool) -> Result<bool> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let destination: Option<String> = transaction.query_row(
            "SELECT destination FROM downloads WHERE id=?1 AND status!='downloading'",
            [id],
            |row| row.get(0),
        ).optional()?;
        let Some(destination) = destination else {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM downloads WHERE id=?1)",
                [id],
                |row| row.get(0),
            )?;
            ensure!(!exists, "Pause the download before deleting it");
            transaction.commit()?;
            return Ok(false);
        };
        let changed = transaction.execute("DELETE FROM downloads WHERE id=?1 AND status!='downloading'", [id])?;
        transaction.commit()?;
        if changed > 0 {
            let record = DownloadRecord {
                id, url: String::new(), file_name: String::new(),
                destination: PathBuf::from(destination), status: DownloadStatus::Paused,
                downloaded_bytes: 0, total_bytes: None, error: None, created_at: 0,
            };
            let connection = self.connection()?;
            connection.execute("DELETE FROM download_http_meta WHERE download_id=?1",[id])?;
            let table_exists: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='download_segment_meta')",
                [], |row| row.get(0),
            )?;
            if table_exists {
                connection.execute("DELETE FROM download_segment_meta WHERE download_id=?1", [id])?;
            }
            if remove_partial {
                let partial = partial_path(&record);
                if partial.exists() { fs::remove_file(partial)?; }
                segmented::cleanup_segment_files(&record);
            }
        }
        Ok(changed > 0)
    }

    pub fn run(&self, id: i64, cancelled: impl FnMut() -> bool, progress: impl FnMut(DownloadProgress)) -> Result<DownloadRecord> {
        self.run_inner(id, None, cancelled, progress)
    }

    /// Run a download while enforcing a hard maximum response size before bytes are written.
    pub fn run_limited(
        &self,
        id: i64,
        max_bytes: u64,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(DownloadProgress),
    ) -> Result<DownloadRecord> {
        ensure!(max_bytes > 0, "Download size limit must be greater than zero");
        self.run_inner(id, Some(max_bytes), cancelled, progress)
    }

    /// Set the shared download bandwidth cap for this manager and all of its clones.
    /// The limit is aggregate across concurrent tasks. `None` means unlimited.
    pub fn set_global_speed_limit(&self, speed_limit_bytes_per_sec: Option<u64>) -> Result<()> {
        if let Some(limit) = speed_limit_bytes_per_sec {
            ensure!(limit > 0, "Speed limit must be greater than zero");
        }
        let mut state = self.rate_limiter.lock().map_err(|_| anyhow!("Download rate limiter is unavailable"))?;
        if state.bytes_per_sec != speed_limit_bytes_per_sec {
            state.bytes_per_sec = speed_limit_bytes_per_sec;
            state.next_allowed = Instant::now();
        }
        Ok(())
    }

    /// Run a download after setting the shared aggregate speed cap.
    /// A zero limit is rejected; `None` means unlimited.
    pub fn run_with_speed_limit(
        &self,
        id: i64,
        speed_limit_bytes_per_sec: Option<u64>,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(DownloadProgress),
    ) -> Result<DownloadRecord> {
        self.set_global_speed_limit(speed_limit_bytes_per_sec)?;
        self.run_inner(id, None, cancelled, progress)
    }

    fn run_inner(
        &self,
        id: i64,
        max_bytes: Option<u64>,
        mut cancelled: impl FnMut() -> bool,
        mut progress: impl FnMut(DownloadProgress),
    ) -> Result<DownloadRecord> {
        let mut record = self.get(id)?.ok_or_else(|| anyhow!("Download task not found"))?;
        ensure!(matches!(record.status, DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed), "Download task is not runnable");
        if cancelled() {
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        if record.downloaded_bytes == 0 {
            self.refresh_remote_filename(&mut record)?;
        }
        if cancelled() {
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        let partial = partial_path(&record);
        let existing = if partial.is_file() { fs::metadata(&partial)?.len() } else { 0 };
        if let Some(limit) = max_bytes {
            ensure!(existing <= limit, "Existing partial download exceeds the size limit");
        }
        let generation = self.claim_download(id, existing, record.total_bytes)?;
        let result = if cancelled() {
            Ok(Transfer::Paused(existing,record.total_bytes))
        } else {
            self.transfer(&record, &partial, existing, max_bytes, generation, &mut cancelled, &mut progress)
        };
        match result {
            Ok(Transfer::Paused(bytes, total)) => self.set_worker_state(id, generation, DownloadStatus::Paused, bytes, total, None)?,
            Ok(Transfer::Complete(bytes, total)) => {
                let final_total=total.or(Some(bytes));
                if record.destination.exists() {
                    self.set_worker_state(id, generation, DownloadStatus::Failed, bytes, final_total, Some("Destination already exists; refusing to overwrite".into()))?;
                    bail!("Destination already exists; refusing to overwrite");
                }
                self.set_worker_state(id, generation,DownloadStatus::Downloading,bytes,final_total,Some("Finalizing download".into()))?;
                let install_result = self.with_worker_lease(id, generation, || {
                    finalize_partial_without_overwrite(&partial, &record.destination)
                        .map_err(anyhow::Error::from)
                });
                if let Err(error) = install_result {
                    let already_exists = error.downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists);
                    let status = if already_exists { DownloadStatus::Failed } else { DownloadStatus::Paused };
                    let _ = self.set_worker_state(id, generation, status, bytes, final_total, Some(error.to_string()));
                    return Err(error).with_context(|| format!("Unable to finalize {}", record.destination.display()));
                }
                self.set_worker_state(id, generation, DownloadStatus::Completed, bytes, final_total, None)?;
            }
            Err(error) => {
                let bytes = fs::metadata(&partial).map(|m| m.len()).unwrap_or(existing);
                if cancelled() {
                    self.set_worker_state(id, generation,DownloadStatus::Paused,bytes,record.total_bytes,None)?;
                } else {
                    let _ = self.set_worker_state(id, generation, DownloadStatus::Failed, bytes, record.total_bytes, Some(error.to_string()));
                    return Err(error);
                }
            }
        }
        self.get(id)?.ok_or_else(|| anyhow!("Download disappeared after transfer"))
    }

    fn refresh_remote_filename(&self, record: &mut DownloadRecord) -> Result<()> {
        let head = self.client.head(&record.url).send();
        let response = match head {
            Ok(response) if response.status().is_success() => Some(response),
            _ => self.client.get(&record.url).header(RANGE, "bytes=0-0").send().ok(),
        };
        let Some(response) = response else { return Ok(()); };
        let Some(header) = response.headers().get(CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()) else { return Ok(()); };
        let Some(name) = content_disposition_filename(header) else { return Ok(()); };
        let file_name = safe_file_name(&name);
        if file_name == record.file_name { return Ok(()); }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let directory = record.destination.parent().context("Download destination has no parent directory")?;
        let destination = unique_destination(&transaction, directory, &file_name)?;
        let changed = transaction.execute("UPDATE downloads SET file_name=?1,destination=?2 WHERE id=?3 AND downloaded_bytes=0",
            params![file_name,destination.to_string_lossy(),record.id])?;
        ensure!(changed == 1, "Download destination changed while refreshing remote filename");
        transaction.commit()?;
        record.file_name = file_name;
        record.destination = destination;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // Keeps the per-task transfer state explicit at the call site.
    fn transfer(&self, record: &DownloadRecord, partial: &Path, existing: u64, max_bytes: Option<u64>, generation: i64, cancelled: &mut impl FnMut() -> bool, progress: &mut impl FnMut(DownloadProgress)) -> Result<Transfer> {
        if cancelled() {
            return Ok(Transfer::Paused(existing,record.total_bytes));
        }
        let saved_validator=if existing>0 {
            self.load_http_resume_validator(record.id)?
        } else { None };
        // Without a persisted strong validator, never append old bytes to a
        // possibly changed representation. Restart from byte zero instead.
        let resume_offset=if saved_validator.is_some(){existing}else{0};
        let mut request=self.client.get(&record.url);
        if let Some(validator)=saved_validator.as_ref().filter(|_|resume_offset>0) {
            request=request
                .header(RANGE,format!("bytes={resume_offset}-"))
                .header(reqwest::header::IF_RANGE,validator.value.as_str());
        }
        let mut response=request.send().context("HTTP request failed")?;
        if cancelled() {
            return Ok(Transfer::Paused(existing,record.total_bytes));
        }
        ensure!(response.status().is_success(),"HTTP server returned {}",response.status());
        let is_partial=response.status()==reqwest::StatusCode::PARTIAL_CONTENT;
        ensure!(resume_offset>0 || !is_partial,"Server returned an unsolicited partial response");
        let append=resume_offset>0 && is_partial;
        let expected_response_end;
        let total;
        let response_validator;
        if append {
            let validator=saved_validator.as_ref().context("Missing saved validator for resumed response")?;
            let content_range=response.headers().get(CONTENT_RANGE)
                .and_then(|value|value.to_str().ok())
                .ok_or_else(||anyhow!("Server returned partial content without Content-Range"))?;
            let (range_start,range_end,range_total)=parse_content_range(content_range)?;
            ensure!(range_start==resume_offset,"Server resumed at byte {range_start}, expected {resume_offset}");
            if let Some(previous_total)=validator.total_bytes {
                ensure!(range_total==Some(previous_total),"Remote resource size changed during single-stream resume");
            }
            let header_name=if validator.name=="etag" { &reqwest::header::ETAG } else { &reqwest::header::LAST_MODIFIED };
            ensure!(
                segmented::single_header_value(response.headers(),header_name)==Some(validator.value.as_str()),
                "Remote resource validator changed during single-stream resume"
            );
            let expected_length=range_end-range_start+1;
            expected_response_end=Some(range_end.checked_add(1).context("Content-Range end overflow")?);
            if let Some(header_length)=parse_content_length(response.headers())? {
                ensure!(header_length==expected_length,"Partial response length does not match Content-Range");
            }
            ensure!(range_total.is_none_or(|value|range_end<value),"Content-Range exceeds the declared file size");
            total=range_total;
            response_validator=None;
        } else {
            let length=parse_content_length(response.headers())?;
            expected_response_end=length;
            total=length;
            response_validator=segmented::response_validator(response.headers());
        }
        let offset=if append { resume_offset } else { 0 };
        ensure!(total.is_none_or(|value|value<=i64::MAX as u64),"Remote resource is too large for the download database");
        if let Some(limit)=max_bytes {
            ensure!(total.is_none_or(|value|value<=limit),"Download exceeds the configured size limit");
            ensure!(offset<=limit,"Existing partial download exceeds the size limit");
        }
        let validator_for_save=if append {
            saved_validator.as_ref().map(|validator|(validator.name.as_str(),validator.value.as_str()))
        } else {
            response_validator.as_ref().map(|(name,value)|(*name,value.as_str()))
        };
        let mut file=if append {
            OpenOptions::new().create(true).append(true).open(partial)?
        } else {
            OpenOptions::new().create(true).write(true).truncate(true).open(partial)?
        };
        // Persist the new validator only after a non-resume response has
        // successfully truncated the old partial. Otherwise a failed truncate
        // could pair old bytes with the new representation's validator.
        self.save_http_resume_validator(record.id,total,validator_for_save)?;
        let mut bytes = offset;
        let transfer_started = Instant::now();
        let mut last_lease_renewal = Instant::now();
        let mut buffer = vec![0_u8; BUFFER_SIZE];
        loop {
            if last_lease_renewal.elapsed() >= Duration::from_secs(30) {
                self.renew_download_lease(record.id, generation)?;
                last_lease_renewal = Instant::now();
            }
            if cancelled() { file.flush()?; file.sync_all()?; return Ok(Transfer::Paused(bytes, total)); }
            let count = match response.read(&mut buffer) {
                Ok(count) => count,
                Err(_error) if cancelled() => {
                    file.flush()?;
                    file.sync_all()?;
                    return Ok(Transfer::Paused(bytes,total));
                }
                Err(error) => {
                    file.flush()?;
                    file.sync_all()?;
                    return Err(error).context("HTTP response stream failed");
                },
            };
            if count == 0 { break; }
            let next_bytes = bytes.checked_add(count as u64).context("Download size overflow")?;
            if let Some(expected) = expected_response_end {
                ensure!(next_bytes <= expected, "HTTP response exceeded its declared byte range");
            }
            if let Some(limit) = max_bytes {
                ensure!(next_bytes <= limit, "Download exceeds the configured size limit");
            }
            let wait = {
                let mut limiter = self.rate_limiter.lock().map_err(|_| anyhow!("Download rate limiter is unavailable"))?;
                limiter.reserve_delay(count, Instant::now())
            };
            let deadline = Instant::now() + wait;
            while Instant::now() < deadline {
                if cancelled() {
                    file.flush()?;
                    file.sync_all()?;
                    return Ok(Transfer::Paused(bytes, total));
                }
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(25)));
            }
            file.write_all(&buffer[..count])?;
            bytes = next_bytes;
            let elapsed = transfer_started.elapsed().as_secs_f64().max(0.001);
            let speed = (bytes.saturating_sub(offset) as f64 / elapsed).round() as u64;
            let eta_seconds = total.map(|total| total.saturating_sub(bytes))
                .filter(|_| speed > 0)
                .map(|remaining| remaining.div_ceil(speed));
            progress(DownloadProgress { downloaded_bytes: bytes, total_bytes: total, speed_bytes_per_sec: speed, eta_seconds });
        }
        file.flush()?; file.sync_all()?;
        if let Some(expected) = expected_response_end {
            ensure!(bytes == expected, "Incomplete HTTP response: expected {expected} bytes, received {bytes}");
        }
        if let Some(total) = total { ensure!(bytes == total, "Incomplete response: expected {total} bytes, received {bytes}"); }
        Ok(Transfer::Complete(bytes, total))
    }

    fn claim_download(&self, id: i64, bytes: u64, total: Option<u64>) -> Result<i64> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = transaction.execute(
            "UPDATE downloads SET status='downloading',downloaded_bytes=?1,total_bytes=?2,error=NULL,lease_until=?3,lease_generation=lease_generation+1
             WHERE id=?4 AND status IN ('queued','paused','failed')",
            params![bytes.min(i64::MAX as u64) as i64, total.map(|v| v.min(i64::MAX as u64) as i64), unix_time_seconds()?.saturating_add(120), id],
        )?;
        ensure!(changed == 1, "Download task is already running or no longer runnable");
        let generation = transaction.query_row("SELECT lease_generation FROM downloads WHERE id=?1", [id], |row| row.get::<_, i64>(0))?;
        transaction.commit()?;
        Ok(generation)
    }

    fn renew_download_lease(&self, id: i64, generation: i64) -> Result<()> {
        let until = unix_time_seconds()?.saturating_add(120);
        let changed = self.connection()?.execute(
            "UPDATE downloads SET lease_until=?1 WHERE id=?2 AND status='downloading' AND lease_generation=?3",
            params![until, id, generation],
        )?;
        ensure!(changed == 1, "Download task ownership was lost to a newer worker");
        Ok(())
    }

    fn ensure_worker_lease(&self, id: i64, generation: i64) -> Result<()> {
        let now = unix_time_seconds()?;
        let valid: bool = self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM downloads WHERE id=?1 AND status='downloading' AND lease_generation=?2 AND lease_until>=?3)",
            params![id, generation, now],
            |row| row.get(0),
        )?;
        ensure!(valid, "Download task ownership was lost to a newer worker");
        Ok(())
    }

    fn with_worker_lease<T>(
        &self,
        id: i64,
        generation: i64,
        operation: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let now = unix_time_seconds()?;
        let valid: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM downloads WHERE id=?1 AND status='downloading' AND lease_generation=?2 AND lease_until>=?3)",
            params![id, generation, now],
            |row| row.get(0),
        )?;
        ensure!(valid, "Download task ownership was lost before filesystem commit");
        let value = operation()?;
        transaction.commit()?;
        Ok(value)
    }

    fn set_worker_state(&self, id: i64, generation: i64, status: DownloadStatus, bytes: u64, total: Option<u64>, error: Option<String>) -> Result<()> {
        let changed = self.connection()?.execute(
            "UPDATE downloads SET status=?1,downloaded_bytes=?2,total_bytes=?3,error=?4,
             lease_until=CASE WHEN ?1='downloading' THEN lease_until ELSE NULL END
             WHERE id=?5 AND status='downloading' AND lease_generation=?6",
            params![status.as_str(), bytes.min(i64::MAX as u64) as i64, total.map(|v| v.min(i64::MAX as u64) as i64), error, id, generation],
        )?;
        ensure!(changed == 1, "Download task ownership was lost before state commit");
        Ok(())
    }

    fn set_state(&self, id: i64, status: DownloadStatus, bytes: u64, total: Option<u64>, error: Option<String>) -> Result<()> {
        self.connection()?.execute("UPDATE downloads SET status=?1,downloaded_bytes=?2,total_bytes=?3,error=?4,lease_until=NULL WHERE id=?5",
            params![status.as_str(), bytes.min(i64::MAX as u64) as i64, total.map(|v| v.min(i64::MAX as u64) as i64), error, id])?;
        Ok(())
    }
}

#[derive(Clone,Debug)]
struct HttpResumeValidator {
    total_bytes:Option<u64>,
    name:String,
    value:String,
}

enum Transfer { Complete(u64, Option<u64>), Paused(u64, Option<u64>) }

fn redirect_allowed(previous: &[Url], next: &Url) -> bool {
    previous.len() < 10
        && (!previous.iter().any(|url| url.scheme() == "https")
            || next.scheme() == "https")
}

fn unix_time_seconds() -> Result<i64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs().min(i64::MAX as u64) as i64)
}

fn map_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let status: String = row.get(4)?;
    let destination: String = row.get(3)?;
    let total: Option<i64> = row.get(6)?;
    Ok(DownloadRecord {
        id: row.get(0)?, url: row.get(1)?, file_name: row.get(2)?, destination: PathBuf::from(destination),
        status: DownloadStatus::parse(&status).map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e)))?,
        downloaded_bytes: row.get::<_, i64>(5)?.max(0) as u64, total_bytes: total.map(|v| v.max(0) as u64),
        error: row.get(7)?, created_at: row.get(8)?,
    })
}

fn parse_content_length(headers:&reqwest::header::HeaderMap)->Result<Option<u64>>{
    let mut values=headers.get_all(CONTENT_LENGTH).iter();
    let Some(value)=values.next() else { return Ok(None); };
    ensure!(values.next().is_none(),"Multiple Content-Length headers are not allowed");
    let text=value.to_str().context("Invalid Content-Length header encoding")?;
    let length=text.parse::<u64>().context("Invalid Content-Length header value")?;
    Ok(Some(length))
}

fn parse_content_range(value: &str) -> Result<(u64, u64, Option<u64>)> {
    let value = value.strip_prefix("bytes ").context("Invalid Content-Range unit")?;
    let (range, total) = value.split_once('/').context("Invalid Content-Range format")?;
    let (start, end) = range.split_once('-').context("Invalid Content-Range interval")?;
    let start = start.parse::<u64>().context("Invalid Content-Range start")?;
    let end = end.parse::<u64>().context("Invalid Content-Range end")?;
    ensure!(start <= end, "Invalid Content-Range interval");
    let total = if total == "*" { None } else {
        let total = total.parse::<u64>().context("Invalid Content-Range total")?;
        ensure!(end < total, "Content-Range exceeds total size");
        Some(total)
    };
    Ok((start, end, total))
}

fn content_disposition_filename(value: &str) -> Option<String> {
    let mut plain = None;
    let mut extended = None;
    for parameter in split_header_parameters(value).into_iter().skip(1) {
        let Some((key, raw)) = parameter.split_once('=') else { continue; };
        let key = key.trim();
        let raw = raw.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("filename*") {
            let mut parts = raw.splitn(3, '\'');
            let charset = parts.next().unwrap_or_default();
            let _language = parts.next();
            let encoded = parts.next();
            extended = encoded.and_then(|value| decode_extended_filename(charset, value));
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(raw.replace("\\\"", "\""));
        }
    }
    extended.or(plain).filter(|name| !name.trim().is_empty())
}

fn split_header_parameters(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped { current.push(ch); escaped = false; continue; }
        if ch == '\\' && quoted { escaped = true; current.push(ch); continue; }
        if ch == '"' { quoted = !quoted; current.push(ch); continue; }
        if ch == ';' && !quoted { parts.push(std::mem::take(&mut current)); }
        else { current.push(ch); }
    }
    parts.push(current);
    parts
}

fn decode_extended_filename(charset: &str, value: &str) -> Option<String> {
    let bytes = percent_decode_header_bytes(value)?;
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("iso-8859-1") || charset.eq_ignore_ascii_case("latin1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else if charset.eq_ignore_ascii_case("us-ascii") && bytes.iter().all(u8::is_ascii) {
        String::from_utf8(bytes).ok()
    } else {
        None
    }
}

fn percent_decode_header_bytes(value: &str) -> Option<Vec<u8>> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = (*bytes.get(index + 1)? as char).to_digit(16)? as u8;
            let low = (*bytes.get(index + 2)? as char).to_digit(16)? as u8;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(decoded)
}

fn safe_file_name(value: &str) -> String {
    // Treat server-provided names as a single portable path component. In
    // particular, Windows strips trailing dots/spaces and reserves device
    // names even when an extension is present.
    let filtered: String = value
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = filtered.trim().trim_matches('.');
    let mut cleaned = String::with_capacity(trimmed.len().min(180));
    for character in trimmed.chars() {
        if cleaned.len() + character.len_utf8() > 180 {
            break;
        }
        cleaned.push(character);
    }
    cleaned = cleaned.trim_end_matches(['.', ' ']).to_owned();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "download".to_owned();
    }

    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or(&cleaned)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            })
        });
    if reserved { format!("_{cleaned}") } else { cleaned }
}

/// Normalize a destination for conservative collision detection. Treating
/// case variants as equal is safe on case-sensitive filesystems too, and
/// prevents two queued tasks from targeting one file on common
/// case-insensitive Windows/macOS volumes.
fn destination_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .nfkc()
        .flat_map(char::to_lowercase)
        .collect()
}

fn unique_destination(connection: &Connection, directory: &Path, file_name: &str) -> Result<PathBuf> {
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|v| v.to_str()).unwrap_or("download");
    let ext = path.extension().and_then(|v| v.to_str());
    let mut statement = connection.prepare("SELECT destination FROM downloads")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let reserved: HashSet<String> = rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|value| destination_key(Path::new(&value)))
        .collect();

    for index in 0..10_000_u32 {
        let name = if index == 0 { file_name.to_owned() } else if let Some(ext) = ext { format!("{stem} ({index}).{ext}") } else { format!("{stem} ({index})") };
        let candidate = directory.join(name);
        let key = destination_key(&candidate);
        if !candidate.exists() && !reserved.contains(&key) {
            return Ok(candidate);
        }
    }
    bail!("Unable to reserve a unique download destination after 10,000 attempts")
}

fn files_equal(left:&Path,right:&Path)->std::io::Result<bool>{
    let mut left=fs::File::open(left)?;
    let mut right=fs::File::open(right)?;
    let mut left_buffer=vec![0u8;BUFFER_SIZE];
    let mut right_buffer=vec![0u8;BUFFER_SIZE];
    loop {
        let left_count=left.read(&mut left_buffer)?;
        let right_count=right.read(&mut right_buffer)?;
        if left_count!=right_count || left_buffer[..left_count]!=right_buffer[..right_count] {
            return Ok(false);
        }
        if left_count==0 { return Ok(true); }
    }
}

fn finalize_partial_without_overwrite(partial:&Path,destination:&Path)->std::io::Result<()>{
    match fs::hard_link(partial,destination) {
        Ok(()) => {
            // The destination is already complete. A failed cleanup must not
            // turn a successful no-clobber install into a failed download.
            let _=fs::remove_file(partial);
            Ok(())
        }
        Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists => Err(error),
        Err(_) => {
            let mut input=fs::File::open(partial)?;
            let mut output=OpenOptions::new().write(true).create_new(true).open(destination)?;
            if let Err(error)=std::io::copy(&mut input,&mut output) {
                drop(output);
                let _=fs::remove_file(destination);
                return Err(error);
            }
            output.flush()?;
            output.sync_all()?;
            drop(output);
            let _=fs::remove_file(partial);
            Ok(())
        }
    }
}

fn partial_path(record: &DownloadRecord) -> PathBuf {
    record.destination.with_file_name(format!(".newtools-download-{}.part", record.id))
}

/// Run a persisted download on CoreRuntime. Progress and cancellation are
/// bridged into the shared task event stream so GUI code never performs I/O.
pub fn spawn_download(runtime: &CoreRuntime, manager: DownloadManager, id: i64) -> TaskHandle {
    spawn_download_with_speed_limit(runtime, manager, id, None)
}

/// Spawn a download after applying an optional manager-wide aggregate speed limit.
pub fn spawn_download_with_speed_limit(
    runtime: &CoreRuntime,
    manager: DownloadManager,
    id: i64,
    speed_limit_bytes_per_sec: Option<u64>,
) -> TaskHandle {
    spawn_download_with_options_and_speed_limit(
        runtime,
        manager,
        id,
        SegmentDownloadOptions::default(),
        speed_limit_bytes_per_sec,
    )
}

/// Spawn a download with explicit per-task range parallelism and a shared bandwidth cap.
pub fn spawn_download_with_options_and_speed_limit(
    runtime: &CoreRuntime,
    manager: DownloadManager,
    id: i64,
    options: SegmentDownloadOptions,
    speed_limit_bytes_per_sec: Option<u64>,
) -> TaskHandle {
    runtime.spawn("http-download", move |context| {
        let result = manager.set_global_speed_limit(speed_limit_bytes_per_sec).and_then(|_| manager.run_segmented(
            id,
            options,
            || context.is_cancelled(),
            |progress| {
                let fraction = progress.fraction().unwrap_or(0.0);
                let message = format!(
                    "download:{id}:{}:{}:{}:{}",
                    progress.downloaded_bytes,
                    progress.total_bytes.map_or_else(|| "unknown".to_owned(), |v| v.to_string()),
                    progress.speed_bytes_per_sec,
                    progress.eta_seconds.map_or_else(|| "unknown".to_owned(), |v| v.to_string()),
                );
                context.report_progress(fraction, message);
            },
        ));
        match result {
            Ok(record) if record.status == DownloadStatus::Completed => context.report_progress(
                1.0,
                format!("download-complete:{}:{}", record.id, record.destination.display()),
            ),
            Ok(record) if record.status == DownloadStatus::Paused => context.report_progress(
                1.0,
                format!("download-paused:{}:{}", record.id, record.downloaded_bytes),
            ),
            Ok(record) => context.report_progress(
                1.0,
                format!("download-state:{}:{:?}", record.id, record.status),
            ),
            Err(error) => context.report_progress(1.0, format!("download-error:{id}:{error}")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Local HTTP test servers must never block the entire workspace test suite
    // forever if a client exits before making all expected requests.
    fn accept_test_connection(
        listener: &std::net::TcpListener,
        deadline: std::time::Instant,
    ) -> std::io::Result<(std::net::TcpStream, std::net::SocketAddr)> {
        loop {
            match listener.accept() {
                Ok((stream, peer)) => {
                    // On Windows, accepted sockets can inherit the listener's
                    // nonblocking mode. Restore blocking mode before test I/O.
                    stream.set_nonblocking(false)?;
                    let timeout = std::time::Duration::from_secs(5);
                    stream.set_read_timeout(Some(timeout))?;
                    stream.set_write_timeout(Some(timeout))?;
                    return Ok((stream, peer));
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "test HTTP server did not receive the expected request",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => return Err(error),
            }
        }
    }

    #[test]
    fn https_redirects_cannot_downgrade_to_http() {
        let https = Url::parse("https://example.com/file").unwrap();
        let https_cdn = Url::parse("https://cdn.example.com/file").unwrap();
        let http = Url::parse("http://cdn.example.com/file").unwrap();
        assert!(redirect_allowed(std::slice::from_ref(&https), &https_cdn));
        assert!(!redirect_allowed(std::slice::from_ref(&https), &http));
        assert!(redirect_allowed(std::slice::from_ref(&http), &https_cdn));
        assert!(!redirect_allowed(&[http.clone(), https.clone()], &http));
        assert!(!redirect_allowed(&vec![https.clone(); 10], &https_cdn));
    }

    #[test]
    fn only_http_schemes_are_supported() {
        assert!(Url::parse("https://example.com/file").is_ok());
        assert!(Url::parse("file:///tmp/file").unwrap().scheme() != "http");
    }

    #[test]
    fn sanitizes_untrusted_file_names() {
        assert_eq!(safe_file_name("../../evil.exe"), "evil.exe");
        assert_eq!(safe_file_name(""), "download");
        assert_eq!(safe_file_name("a:b?.zip"), "ab.zip");
        assert_eq!(safe_file_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_file_name("LPT1"), "_LPT1");
    }

    #[test]
    fn sanitizes_windows_trailing_characters_and_extended_device_names() {
        assert_eq!(safe_file_name("report.txt. "), "report.txt");
        assert_eq!(safe_file_name("folder. "), "folder");
        assert_eq!(safe_file_name("CON .txt"), "_CON .txt");
        assert_eq!(safe_file_name("COM¹.log"), "_COM¹.log");
        assert_eq!(safe_file_name("LPT³"), "_LPT³");
    }

    #[test]
    fn truncation_never_leaves_a_windows_forbidden_trailing_character() {
        let name = format!("{}. ", "a".repeat(179));
        let safe = safe_file_name(&name);
        assert!(safe.len() <= 180);
        assert!(!safe.ends_with('.') && !safe.ends_with(' '));
    }

    #[test]
    fn unicode_filename_truncation_respects_filesystem_byte_limits() {
        let safe = safe_file_name(&"界".repeat(100));
        assert!(safe.len() <= 180);
        assert!(safe.chars().count() <= 60);
        assert!(safe.chars().all(|character| character == '界'));
    }

    #[test]
    fn opening_second_manager_does_not_pause_a_live_download_lease() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let db = temp.path().join("downloads.db");
        let manager = DownloadManager::open(&db).unwrap();
        let task = manager.enqueue("https://example.com/file.bin", &output).unwrap();
        manager.claim_download(task.id, 0, None).unwrap();
        let record = manager.get(task.id).unwrap().unwrap();
        let merge_staging = partial_path(&record).with_extension("merge");
        fs::write(&merge_staging, b"active merge staging").unwrap();

        let second_manager = DownloadManager::open(&db).unwrap();
        let current = second_manager.get(task.id).unwrap().unwrap();
        assert_eq!(current.status, DownloadStatus::Downloading);
        assert!(merge_staging.exists(), "a second manager must not remove a live merge staging file");
    }

    #[test]
    fn expired_worker_generation_cannot_renew_or_commit_after_reclaim() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("out");
        fs::create_dir(&output).unwrap();
        let database = dir.path().join("downloads.db");
        let first = DownloadManager::open(&database).unwrap();
        let task = first.enqueue("https://example.test/file.bin", &output).unwrap();
        let old_generation = first.claim_download(task.id, 0, Some(10)).unwrap();
        first.connection().unwrap().execute(
            "UPDATE downloads SET lease_until=0 WHERE id=?1", [task.id]
        ).unwrap();

        let second = DownloadManager::open(&database).unwrap();
        let new_generation = second.claim_download(task.id, 0, Some(10)).unwrap();
        assert!(new_generation > old_generation);
        assert!(first.renew_download_lease(task.id, old_generation).is_err());
        assert!(first.ensure_worker_lease(task.id, old_generation).is_err());
        assert!(first.set_worker_state(
            task.id, old_generation, DownloadStatus::Failed, 9, Some(10), Some("stale".into())
        ).is_err());
        second.ensure_worker_lease(task.id, new_generation).unwrap();

        second.renew_download_lease(task.id, new_generation).unwrap();
        second.set_worker_state(task.id, new_generation, DownloadStatus::Paused, 4, Some(10), None).unwrap();
        let record = second.get(task.id).unwrap().unwrap();
        assert_eq!(record.status, DownloadStatus::Paused);
        assert_eq!(record.downloaded_bytes, 4);
    }

    #[test]
    fn opening_manager_recovers_expired_download_lease() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let db = temp.path().join("downloads.db");
        let manager = DownloadManager::open(&db).unwrap();
        let task = manager.enqueue("https://example.com/file.bin", &output).unwrap();
        manager.claim_download(task.id, 0, None).unwrap();
        manager.connection().unwrap().execute(
            "UPDATE downloads SET lease_until=0 WHERE id=?1",
            [task.id],
        ).unwrap();

        let recovered = DownloadManager::open(&db).unwrap().get(task.id).unwrap().unwrap();
        assert_eq!(recovered.status, DownloadStatus::Paused);
        assert_eq!(recovered.error.as_deref(), Some("Interrupted download recovered after lease expiry"));
    }

    #[test]
    fn persists_queue_and_avoids_overwrite_names() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("file.zip"), b"existing").unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let first = manager.enqueue("https://example.com/file.zip", &output).unwrap();
        let second = manager.enqueue("https://example.com/file.zip", &output).unwrap();
        assert_eq!(first.status, DownloadStatus::Queued);
        assert_ne!(first.destination, second.destination);
        assert_eq!(manager.list(20).unwrap().len(), 2);
    }

    #[test]
    fn destination_keys_normalize_unicode_equivalent_names() {
        let composed = Path::new("/downloads/café.zip");
        let decomposed = Path::new("/downloads/café.zip");
        assert_eq!(destination_key(composed), destination_key(decomposed));
        assert_eq!(
            destination_key(Path::new("/downloads/Ａrchive.zip")),
            destination_key(Path::new("/downloads/Archive.zip"))
        );
    }

    #[test]
    fn destination_reservations_are_case_insensitive() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();

        let first = manager.enqueue("https://example.com/Archive.ZIP", &output).unwrap();
        let second = manager.enqueue("https://example.com/archive.zip", &output).unwrap();

        assert_ne!(destination_key(&first.destination), destination_key(&second.destination));
        assert!(second.destination.file_name().unwrap().to_string_lossy().contains("(1)"));
    }

    #[test]
    fn destination_reservation_exhaustion_returns_error_instead_of_unreserved_path() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let connection = manager.connection().unwrap();
        for index in 0..10_000_u32 {
            let name = if index == 0 { "file.zip".to_owned() } else { format!("file ({index}).zip") };
            let destination = output.join(name);
            connection.execute(
                "INSERT INTO downloads(url,file_name,destination,status,created_at) VALUES ('https://example.com/x','x',?1,'queued',0)",
                [destination.to_string_lossy().as_ref()],
            ).unwrap();
        }
        assert!(unique_destination(&connection, &output, "file.zip").is_err());
    }

    #[test]
    fn single_stream_resume_rejects_a_changed_entity_validator_before_appending() {
        use std::io::{BufRead,BufReader,Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut reader=BufReader::new(stream);
            let mut request=String::new();
            loop {
                let mut line=String::new();
                if reader.read_line(&mut line).unwrap()==0 || line=="\r\n" { break; }
                request.push_str(&line);
            }
            let lower=request.to_ascii_lowercase();
            assert!(lower.contains("range: bytes=3-"));
            assert!(lower.contains("if-range: \"v1\""));
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Length: 7\r\nContent-Range: bytes 3-9/10\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(b"newdata").unwrap();
        });

        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task=manager.enqueue(&format!("http://{address}/file.bin"),&output).unwrap();
        let partial=partial_path(&task);
        fs::write(&partial,b"old").unwrap();
        manager.set_state(task.id,DownloadStatus::Paused,3,Some(10),None).unwrap();
        manager.save_http_resume_validator(task.id,Some(10),Some(("etag","\"v1\""))).unwrap();

        assert!(manager.run(task.id,||false, |_|{}).is_err());
        server.join().unwrap();
        assert_eq!(fs::read(&partial).unwrap(),b"old");
        assert!(!task.destination.exists());
    }

    #[test]
    fn single_stream_if_range_mismatch_restarts_with_new_representation() {
        use std::io::{BufRead,BufReader,Read,Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut reader=BufReader::new(stream);
            let mut request=String::new();
            loop {
                let mut line=String::new();
                if reader.read_line(&mut line).unwrap()==0 || line=="\r\n" { break; }
                request.push_str(&line);
            }
            let lower=request.to_ascii_lowercase();
            assert!(lower.contains("range: bytes=3-"));
            assert!(lower.contains("if-range: \"v1\""));
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(b"new").unwrap();
        });

        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task=manager.enqueue(&format!("http://{address}/file.bin"),&output).unwrap();
        let partial=partial_path(&task);
        fs::write(&partial,b"old").unwrap();
        manager.set_state(task.id,DownloadStatus::Paused,3,Some(10),None).unwrap();
        manager.save_http_resume_validator(task.id,Some(10),Some(("etag","\"v1\""))).unwrap();

        let completed=manager.run(task.id,||false, |_|{}).unwrap();
        server.join().unwrap();
        assert_eq!(completed.status,DownloadStatus::Completed);
        assert_eq!(fs::read(&task.destination).unwrap(),b"new");
        let validator=manager.load_http_resume_validator(task.id).unwrap().unwrap();
        assert_eq!(validator.value,"\"v2\"");
        assert_eq!(validator.total_bytes,Some(3));
    }

    #[test]
    fn single_stream_resume_without_strong_validator_restarts_from_zero() {
        use std::io::{BufRead,BufReader,Read,Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut reader=BufReader::new(stream);
            let mut request=String::new();
            loop {
                let mut line=String::new();
                if reader.read_line(&mut line).unwrap()==0 || line=="\r\n" { break; }
                request.push_str(&line);
            }
            let lower=request.to_ascii_lowercase();
            assert!(!lower.contains("range:"));
            assert!(!lower.contains("if-range:"));
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"v2\"\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(b"new").unwrap();
        });

        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task=manager.enqueue(&format!("http://{address}/file.bin"),&output).unwrap();
        let partial=partial_path(&task);
        fs::write(&partial,b"old-partial").unwrap();
        manager.set_state(task.id,DownloadStatus::Paused,11,None,None).unwrap();

        let completed=manager.run(task.id,||false, |_|{}).unwrap();
        server.join().unwrap();
        assert_eq!(completed.status,DownloadStatus::Completed);
        assert_eq!(fs::read(&task.destination).unwrap(),b"new");
        assert!(!partial.exists());
        let validator=manager.load_http_resume_validator(task.id).unwrap().unwrap();
        assert_eq!(validator.name,"etag");
        assert_eq!(validator.value,"\"v2\"");
    }

    #[test]
    fn cancellation_does_not_claim_or_start_single_stream_download() {
        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();

        let queued=manager.enqueue("http://127.0.0.1:1/queued.bin",&output).unwrap();
        manager.set_state(queued.id,DownloadStatus::Queued,1,Some(10),None).unwrap();
        let unchanged=manager.run(queued.id,||true, |_|{}).unwrap();
        assert_eq!(unchanged.status,DownloadStatus::Queued);

        let paused=manager.enqueue("http://127.0.0.1:1/paused.bin",&output).unwrap();
        manager.set_state(paused.id,DownloadStatus::Paused,1,Some(10),None).unwrap();
        let mut checks=0;
        let cancelled=manager.run(paused.id,||{checks+=1;checks>=3}, |_|{}).unwrap();
        assert_eq!(cancelled.status,DownloadStatus::Paused);
        assert_eq!(manager.get(paused.id).unwrap().unwrap().status,DownloadStatus::Paused);
    }

    #[test]
    fn finalization_installs_complete_partial_without_replacing_existing_files() {
        let temp=tempfile::tempdir().unwrap();
        let partial=temp.path().join("partial.part");
        let destination=temp.path().join("final.bin");
        fs::write(&partial,b"complete-data").unwrap();
        finalize_partial_without_overwrite(&partial,&destination).unwrap();
        assert!(!partial.exists());
        assert_eq!(fs::read(&destination).unwrap(),b"complete-data");
    }

    #[test]
    fn finalization_never_overwrites_an_existing_destination() {
        let temp=tempfile::tempdir().unwrap();
        let partial=temp.path().join("partial.part");
        let destination=temp.path().join("final.bin");
        fs::write(&partial,b"new-data").unwrap();
        fs::write(&destination,b"existing-data").unwrap();
        let error=finalize_partial_without_overwrite(&partial,&destination).unwrap_err();
        assert_eq!(error.kind(),std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&partial).unwrap(),b"new-data");
        assert_eq!(fs::read(&destination).unwrap(),b"existing-data");
    }

    #[test]
    fn reopening_recovers_a_file_installed_before_completion_state_commit() {
        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let database=temp.path().join("downloads.db");
        let manager=DownloadManager::open(&database).unwrap();
        let task=manager.enqueue("https://example.com/file.bin",&output).unwrap();
        let partial=partial_path(&task);
        fs::write(&partial,b"done").unwrap();
        fs::write(&task.destination,b"done").unwrap();
        manager.set_state(task.id,DownloadStatus::Downloading,4,Some(4),Some("Finalizing download".into())).unwrap();
        drop(manager);

        let reopened=DownloadManager::open(&database).unwrap();
        let recovered=reopened.get(task.id).unwrap().unwrap();
        assert_eq!(recovered.status,DownloadStatus::Completed);
        assert!(!partial.exists());
    }

    #[test]
    fn reopening_keeps_partial_when_finalization_never_installed_destination() {
        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let database=temp.path().join("downloads.db");
        let manager=DownloadManager::open(&database).unwrap();
        let task=manager.enqueue("https://example.com/file.bin",&output).unwrap();
        let partial=partial_path(&task);
        fs::write(&partial,b"part").unwrap();
        manager.set_state(task.id,DownloadStatus::Downloading,4,Some(4),Some("Finalizing download".into())).unwrap();
        drop(manager);

        let reopened=DownloadManager::open(&database).unwrap();
        let recovered=reopened.get(task.id).unwrap().unwrap();
        assert_eq!(recovered.status,DownloadStatus::Paused);
        assert!(partial.exists());
        assert!(recovered.error.unwrap().contains("available to resume"));
    }

    #[test]
    fn reopening_manager_recovers_interrupted_tasks_as_paused() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let database = temp.path().join("downloads.db");
        let manager = DownloadManager::open(&database).unwrap();
        let task = manager.enqueue("https://example.com/file.bin", &output).unwrap();
        manager.set_state(task.id, DownloadStatus::Downloading, 123, Some(500), None).unwrap();
        drop(manager);
        let reopened = DownloadManager::open(&database).unwrap();
        let recovered = reopened.get(task.id).unwrap().unwrap();
        assert_eq!(recovered.status, DownloadStatus::Paused);
        assert_eq!(recovered.downloaded_bytes, 123);
    }

    #[test]
    fn parses_content_disposition_filename_and_rfc5987() {
        assert_eq!(content_disposition_filename("attachment; filename=\"report final.pdf\"").as_deref(), Some("report final.pdf"));
        assert_eq!(content_disposition_filename("attachment; filename=plain.txt; filename*=UTF-8'en'%E6%B5%8B%E8%AF%95.txt").as_deref(), Some("测试.txt"));
        assert_eq!(content_disposition_filename("inline; filename=\"a;b.txt\"").as_deref(), Some("a;b.txt"));
        assert_eq!(content_disposition_filename("attachment").as_deref(), None);
        assert_eq!(content_disposition_filename("attachment; filename*=UTF-8''bad%ZZ"), None);
        assert_eq!(content_disposition_filename("attachment; filename*=ISO-8859-1''caf%E9.txt").as_deref(), Some("café.txt"));
        assert_eq!(content_disposition_filename("attachment; filename=backup.txt; filename*=UTF-16''bad").as_deref(), Some("backup.txt"));
        assert_eq!(content_disposition_filename("attachment; filename=backup.txt; filename*=UTF-8''bad%ZZ").as_deref(), Some("backup.txt"));
    }

    #[test]
    fn content_length_rejects_malformed_and_duplicate_headers() {
        use reqwest::header::{HeaderMap,HeaderValue};
        let mut headers=HeaderMap::new();
        assert_eq!(parse_content_length(&headers).unwrap(),None);
        headers.insert(CONTENT_LENGTH,HeaderValue::from_static("42"));
        assert_eq!(parse_content_length(&headers).unwrap(),Some(42));
        headers.insert(CONTENT_LENGTH,HeaderValue::from_static("four"));
        assert!(parse_content_length(&headers).is_err());
        headers.insert(CONTENT_LENGTH,HeaderValue::from_static("-1"));
        assert!(parse_content_length(&headers).is_err());
        headers.remove(CONTENT_LENGTH);
        headers.append(CONTENT_LENGTH,HeaderValue::from_static("42"));
        headers.append(CONTENT_LENGTH,HeaderValue::from_static("42"));
        assert!(parse_content_length(&headers).is_err());
    }

    #[test]
    fn parses_and_validates_content_range_headers() {
        assert_eq!(parse_content_range("bytes 10-19/30").unwrap(), (10, 19, Some(30)));
        assert_eq!(parse_content_range("bytes 10-19/*").unwrap(), (10, 19, None));
        assert!(parse_content_range("items 10-19/30").is_err());
        assert!(parse_content_range("bytes 20-19/30").is_err());
        assert!(parse_content_range("bytes 10-30/30").is_err());
    }

    #[test]
    fn download_claim_is_exclusive_across_manager_instances() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let database = temp.path().join("downloads.db");
        let first = DownloadManager::open(&database).unwrap();
        let second = DownloadManager::open(&database).unwrap();
        let task = first.enqueue("https://example.com/file.bin", &output).unwrap();
        first.claim_download(task.id, 0, None).unwrap();
        assert!(second.claim_download(task.id, 0, None).is_err());
    }

    #[test]
    fn active_download_cannot_be_deleted_and_paused_partial_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task = manager.enqueue("https://example.com/file.bin", &output).unwrap();
        manager.claim_download(task.id, 0, None).unwrap();
        assert!(manager.delete(task.id, true).is_err());
        let record = manager.get(task.id).unwrap().unwrap();
        let partial = partial_path(&record);
        fs::write(&partial, b"partial").unwrap();
        manager.set_state(task.id, DownloadStatus::Paused, 7, None, None).unwrap();
        assert!(manager.delete(task.id, true).unwrap());
        assert!(!partial.exists());
        assert!(manager.get(task.id).unwrap().is_none());
    }

    #[test]
    fn strong_http_resume_validator_survives_manager_reopen() {
        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let database=temp.path().join("downloads.db");
        let manager=DownloadManager::open(&database).unwrap();
        let task=manager.enqueue("https://example.com/file.bin",&output).unwrap();
        manager.save_http_resume_validator(task.id,Some(123),Some(("etag","\"v1\""))).unwrap();
        drop(manager);

        let reopened=DownloadManager::open(&database).unwrap();
        let validator=reopened.load_http_resume_validator(task.id).unwrap().unwrap();
        assert_eq!(validator.total_bytes,Some(123));
        assert_eq!(validator.name,"etag");
        assert_eq!(validator.value,"\"v1\"");
    }

    #[test]
    fn deleting_active_task_is_rejected_without_removing_worker_artifacts() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task = manager.enqueue("https://example.com/file.bin", &output).unwrap();
        let partial = partial_path(&task);
        fs::write(&partial, b"active-partial").unwrap();
        manager.set_state(task.id, DownloadStatus::Downloading, 14, Some(100), None).unwrap();

        assert!(manager.delete(task.id, true).is_err());
        assert!(manager.get(task.id).unwrap().is_some());
        assert_eq!(fs::read(&partial).unwrap(), b"active-partial");
    }

    #[test]
    fn deleting_task_with_kept_partial_removes_resume_metadata() {
        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task=manager.enqueue("https://example.com/file.bin",&output).unwrap();
        let partial=partial_path(&task);
        fs::write(&partial,b"partial").unwrap();
        manager.save_http_resume_validator(task.id,Some(100),Some(("etag","\"v1\""))).unwrap();
        manager.set_state(task.id,DownloadStatus::Paused,7,Some(100),None).unwrap();
        assert!(manager.delete(task.id,false).unwrap());
        assert!(partial.exists());
        assert!(manager.load_http_resume_validator(task.id).unwrap().is_none());
    }

    #[test]
    fn deleting_completed_task_never_deletes_the_finished_file() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task = manager.enqueue("https://example.com/file.bin", &output).unwrap();
        fs::write(&task.destination, b"finished").unwrap();
        manager.set_state(task.id, DownloadStatus::Completed, 8, Some(8), None).unwrap();
        assert!(manager.delete(task.id, true).unwrap());
        assert_eq!(fs::read(&task.destination).unwrap(), b"finished");
    }

    #[test]
    fn progressing_download_is_not_cut_off_by_a_total_timeout() {
        use std::io::{Read,Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (mut stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut request=[0u8;1024];
            let _=stream.read(&mut request);
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n").unwrap();
            stream.flush().unwrap();
            for byte in b"data" {
                stream.write_all(&[*byte]).unwrap();
                stream.flush().unwrap();
                std::thread::sleep(Duration::from_millis(100));
            }
        });

        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let mut manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        manager.client=Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .build().unwrap();
        let task=manager.enqueue(&format!("http://{address}/slow.bin"),&output).unwrap();
        manager.set_state(task.id,DownloadStatus::Paused,1,None,None).unwrap();

        let completed=manager.run(task.id,||false, |_|{}).unwrap();
        server.join().unwrap();
        assert_eq!(completed.status,DownloadStatus::Completed);
        assert_eq!(fs::read(&task.destination).unwrap(),b"data");
    }

    #[test]
    fn cancellation_during_blocked_response_read_finishes_as_paused() {
        use std::io::{Read,Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let (request_received, request_started)=std::sync::mpsc::channel();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (mut stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut request=[0u8;1024];
            let _=stream.read(&mut request);
            request_received.send(()).unwrap();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n").unwrap();
            stream.flush().unwrap();
            // Keep the response body pending long enough for the cancellation
            // signal to arrive while the client is blocked in Response::read.
            std::thread::sleep(Duration::from_millis(250));
            stream.write_all(b"0123456789").unwrap();
            stream.flush().unwrap();
        });

        let temp=tempfile::tempdir().unwrap();
        let output=temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let mut manager=DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        manager.client=Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(2))
            .build().unwrap();
        let task=manager.enqueue(&format!("http://{address}/slow.bin"),&output).unwrap();
        manager.set_state(task.id,DownloadStatus::Paused,1,None,None).unwrap();
        let cancelled=Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal=cancelled.clone();
        let canceller=std::thread::spawn(move || {
            request_started.recv_timeout(Duration::from_secs(5)).expect("client request must reach the test server before cancellation");
            std::thread::sleep(Duration::from_millis(40));
            signal.store(true,std::sync::atomic::Ordering::Release);
        });

        let result=manager.run(task.id,||cancelled.load(std::sync::atomic::Ordering::Acquire), |_|{}).unwrap();
        canceller.join().unwrap();
        server.join().unwrap();
        assert_eq!(result.status,DownloadStatus::Paused);
        assert_eq!(manager.get(task.id).unwrap().unwrap().status,DownloadStatus::Paused);
    }

    #[test]
    fn bounded_download_rejects_declared_oversized_response_before_writing() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (mut stream, _) = accept_test_connection(&listener, deadline).unwrap();
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request);
            let body = b"12345678";
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            ).unwrap();
            stream.write_all(body).unwrap();
        });

        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task = manager.enqueue(&format!("http://{address}/file.bin"), &output).unwrap();

        assert!(manager.run_limited(task.id, 4, || false, |_| {}).is_err());
        server.join().unwrap();
        assert!(!task.destination.exists());
        assert!(manager.delete(task.id, true).unwrap());
    }

    #[test]
    fn global_speed_limit_is_shared_by_manager_clones() {
        let temp = tempfile::tempdir().unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let worker_manager = manager.clone();
        manager.set_global_speed_limit(Some(2048)).unwrap();
        assert_eq!(worker_manager.rate_limiter.lock().unwrap().bytes_per_sec, Some(2048));
        worker_manager.set_global_speed_limit(None).unwrap();
        assert_eq!(manager.rate_limiter.lock().unwrap().bytes_per_sec, None);
    }

    #[test]
    fn aggregate_rate_limiter_shares_bandwidth_reservations() {
        let now = Instant::now();
        let mut state = RateLimitState { bytes_per_sec: Some(1024), next_allowed: now };
        assert_eq!(state.reserve_delay(1024, now), Duration::ZERO);
        assert_eq!(state.reserve_delay(512, now), Duration::from_millis(1000));
        assert_eq!(state.reserve_delay(512, now), Duration::from_millis(1500));
    }

    #[test]
    fn zero_speed_limit_is_rejected_before_network_access() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager = DownloadManager::open(temp.path().join("downloads.db")).unwrap();
        let task = manager.enqueue("http://127.0.0.1:1/file.bin", &output).unwrap();
        assert!(manager.run_with_speed_limit(task.id, Some(0), || false, |_| {}).is_err());
        assert_eq!(manager.get(task.id).unwrap().unwrap().status, DownloadStatus::Queued);
    }

    #[test]
    fn unknown_length_has_indeterminate_progress() {
        assert_eq!(DownloadProgress { downloaded_bytes: 1, total_bytes: None, speed_bytes_per_sec: 1, eta_seconds: None }.fraction(), None);
        assert_eq!(DownloadProgress { downloaded_bytes: 5, total_bytes: Some(5), speed_bytes_per_sec: 5, eta_seconds: Some(0) }.fraction(), Some(1.0));
    }
}
