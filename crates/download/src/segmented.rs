//! Parallel HTTP range downloader with durable per-segment partial files.
use super::*;
use reqwest::header::{ETAG, LAST_MODIFIED, IF_RANGE};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentDownloadOptions {
    pub connections: usize,
}
impl Default for SegmentDownloadOptions {
    fn default() -> Self { Self { connections: 4 } }
}

#[derive(Clone, Debug)]
struct Probe { total: u64, validator_name: Option<&'static str>, validator: Option<String> }

#[derive(Clone, Copy, Debug)]
struct SegmentRange { start: u64, end: u64, total: u64 }

impl DownloadManager {
    /// Download using independent HTTP byte ranges. Each range is stored in a
    /// task-specific file, so process restarts resume only missing bytes.
    /// Servers without reliable byte-range support fall back to the existing
    /// single-stream implementation.
    pub fn run_segmented(
        &self,
        id: i64,
        options: SegmentDownloadOptions,
        mut cancelled: impl FnMut() -> bool,
        mut progress: impl FnMut(DownloadProgress),
    ) -> Result<DownloadRecord> {
        ensure!((2..=16).contains(&options.connections), "Segment connection count must be between 2 and 16");
        let mut record = self.get(id)?.ok_or_else(|| anyhow!("Download task not found"))?;
        ensure!(
            matches!(record.status, DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed),
            "Download task is not runnable"
        );
        if cancelled() {
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        if record.downloaded_bytes == 0 {
            self.refresh_remote_filename(&mut record)?;
        }
        if cancelled() {
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        let probe_result = self.probe_ranges(&record.url);
        if cancelled() {
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        let probe = match probe_result {
            Ok(Some(probe)) if probe.total >= options.connections as u64 && probe.validator.is_some() => probe,
            _ => {
                // Do not mutate segment state before the single-stream path
                // successfully claims the task. Existing chunks are inert in
                // this mode and can be safely reconsidered by a later probe.
                let result=self.run(id,cancelled,progress);
                if let Ok(record)=&result {
                    if record.status==DownloadStatus::Completed {
                        cleanup_segment_files(record);
                        if let Ok(connection)=self.connection() {
                            let exists:bool=connection.query_row(
                                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='download_segment_meta')",
                                [],|row|row.get(0),
                            ).unwrap_or(false);
                            if exists {
                                let _=connection.execute("DELETE FROM download_segment_meta WHERE download_id=?1",[id]);
                            }
                        }
                    }
                }
                return result;
            }
        };

        // Keep several more durable chunks than workers. A fast worker can
        // claim additional ranges while a slow worker is still transferring
        // its current chunk, avoiding the fixed-segment tail bottleneck.
        ensure!(probe.total<=i64::MAX as u64,"Remote resource is too large for the download database");
        if cancelled() {
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        // Claim before touching the segment manifest or deleting stale chunks.
        // A concurrent run for this task must fail its claim first.
        let preclaim_bytes=self.segment_bytes(id).unwrap_or(record.downloaded_bytes).min(probe.total);
        let generation = self.claim_download(id,preclaim_bytes,Some(probe.total))?;
        if cancelled() {
            self.set_worker_state(id,generation,DownloadStatus::Paused,preclaim_bytes,Some(probe.total),None)?;
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        let (preferred_count, _) = chunk_layout(probe.total);
        let (chunk_count,chunk_len)=match self.ensure_segment_metadata(id,&probe,preferred_count) {
            Ok(layout)=>layout,
            Err(error)=>{
                let bytes=self.segment_bytes(id).unwrap_or(record.downloaded_bytes);
                let _=self.set_worker_state(id,generation,DownloadStatus::Paused,bytes,Some(probe.total),Some(error.to_string()));
                return Err(error);
            }
        };
        let worker_count = options.connections.min(chunk_count);
        let whole = partial_path(&record);
        let initial_bytes=self.segment_bytes(id)?;
        self.set_worker_state(id,generation,DownloadStatus::Downloading,initial_bytes,Some(probe.total),None)?;
        if cancelled() {
            self.set_worker_state(id,generation,DownloadStatus::Paused,initial_bytes,Some(probe.total),None)?;
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let next_chunk = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<std::result::Result<(), String>>();
        let mut first_error: Option<anyhow::Error> = None;
        let mut cancellation_requested = false;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _worker in 0..worker_count {
                let tx = tx.clone();
                let stop = stop.clone();
                let next_chunk = next_chunk.clone();
                let manager = self.clone();
                let url = record.url.clone();
                let whole = whole.clone();
                let validator_name = probe.validator_name;
                let validator = probe.validator.clone();
                handles.push(scope.spawn(move || {
                    let result = (|| -> Result<()> {
                        loop {
                            if stop.load(Ordering::Acquire) {
                                break;
                            }
                            let index = next_chunk.fetch_add(1, Ordering::AcqRel);
                            if index >= chunk_count {
                                break;
                            }
                            let start = index as u64 * chunk_len;
                            let end = (start + chunk_len).min(probe.total) - 1;
                            let path = segment_path(&whole, index);
                            let mut last_error = None;
                            let mut completed = false;
                            for attempt in 0..3 {
                                match manager.download_segment(
                                    &url,
                                    &path,
                                    SegmentRange { start, end, total: probe.total },
                                    validator_name.zip(validator.as_deref()),
                                    &stop,
                                    Some((id, generation)),
                                ) {
                                    Ok(bytes) if bytes == end - start + 1 => {
                                        completed = true;
                                        break;
                                    }
                                    Ok(_) => {
                                        last_error = Some(anyhow!("Chunk stopped before completion"));
                                    }
                                    Err(error) => last_error = Some(error),
                                }
                                if attempt < 2 && !stop.load(Ordering::Acquire) {
                                    if wait_for_retry(&stop,Duration::from_millis(200 * (attempt + 1))) {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                            if !completed {
                                return Err(last_error.unwrap_or_else(|| anyhow!("Chunk stopped before completion")));
                            }
                        }
                        Ok(())
                    })();
                    let _ = tx.send(result.map_err(|error| error.to_string()));
                }));
            }
            drop(tx);
            let mut finished_workers = 0usize;
            let mut last_bytes = self.segment_bytes(id).unwrap_or(0);
            let mut last_sample_bytes = last_bytes;
            let mut last_sample_at = Instant::now();
            let mut last_lease_renewal = Instant::now();
            while finished_workers < worker_count {
                if last_lease_renewal.elapsed() >= Duration::from_secs(30) {
                    if let Err(error) = self.renew_download_lease(id,generation) {
                        if first_error.is_none() { first_error = Some(error); }
                        stop.store(true, Ordering::Release);
                    }
                    last_lease_renewal = Instant::now();
                }
                if cancelled() {
                    cancellation_requested = true;
                    stop.store(true, Ordering::Release);
                }
                match rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(Ok(())) => finished_workers += 1,
                    Ok(Err(error)) => {
                        if first_error.is_none() {
                            first_error = Some(anyhow!(error));
                        }
                        stop.store(true, Ordering::Release);
                        finished_workers += 1;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                let current = self.segment_bytes(id).unwrap_or(last_bytes);
                if current != last_bytes {
                    last_bytes = current;
                    let now = Instant::now();
                    let elapsed = now.duration_since(last_sample_at).as_secs_f64().max(0.001);
                    let speed = ((current.saturating_sub(last_sample_bytes)) as f64 / elapsed).round() as u64;
                    last_sample_bytes = current;
                    last_sample_at = now;
                    let eta_seconds = (speed > 0).then(|| probe.total.saturating_sub(current).div_ceil(speed));
                    if let Err(error) = self.connection().and_then(|connection| {
                        let changed = connection.execute(
                            "UPDATE downloads SET downloaded_bytes=?1,total_bytes=?2 WHERE id=?3 AND status='downloading' AND lease_generation=?4 AND lease_until>=?5",
                            params![
                                current.min(i64::MAX as u64) as i64,
                                probe.total.min(i64::MAX as u64) as i64,
                                id,
                                generation,
                                unix_time_seconds()?
                            ],
                        )?;
                        ensure!(changed == 1, "Download task ownership was lost before progress commit");
                        Ok(())
                    }) {
                        if first_error.is_none() { first_error = Some(error); }
                        stop.store(true, Ordering::Release);
                    } else {
                        progress(DownloadProgress {
                        downloaded_bytes: current,
                        total_bytes: Some(probe.total),
                        speed_bytes_per_sec: speed,
                        eta_seconds,
                        });
                    }
                }
            }
            for handle in handles {
                if handle.join().is_err() && first_error.is_none() {
                    first_error = Some(anyhow!("Segment worker panicked"));
                }
            }
        });

        let downloaded = self.segment_bytes(id)?;
        if cancellation_requested || cancelled() {
            self.set_worker_state(id,generation, DownloadStatus::Paused, downloaded, Some(probe.total), None)?;
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        if let Some(error) = first_error {
            self.set_worker_state(id,generation, DownloadStatus::Paused, downloaded, Some(probe.total), Some(error.to_string()))?;
            return Err(error);
        }
        if downloaded != probe.total {
            let error=anyhow!("Segmented download is incomplete");
            self.set_worker_state(id,generation,DownloadStatus::Paused,downloaded,Some(probe.total),Some(error.to_string()))?;
            return Err(error);
        }
        if cancelled() {
            self.set_worker_state(id,generation,DownloadStatus::Paused,downloaded,Some(probe.total),None)?;
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        let mut merge_lease_lost = false;
        let mut last_merge_lease_renewal = Instant::now();
        let mut merge_cancelled = || {
            if cancelled() {
                return true;
            }
            if last_merge_lease_renewal.elapsed() >= Duration::from_secs(30) {
                if self.renew_download_lease(id, generation).is_err() {
                    merge_lease_lost = true;
                    return true;
                }
                last_merge_lease_renewal = Instant::now();
            } else if self.ensure_worker_lease(id, generation).is_err() {
                merge_lease_lost = true;
                return true;
            }
            false
        };
        let merge_result = merge_segments_cancellable_with_callbacks(
            &whole,
            chunk_count,
            probe.total,
            &mut merge_cancelled,
            &mut |backup, whole, total| {
                self.with_worker_lease(id, generation, || recover_merge_backup(backup, whole, total))
            },
            &mut |temp, whole, backup, had_previous| {
                self.with_worker_lease(id, generation, || {
                    install_merged_file(temp, whole, backup, had_previous)
                })
            },
        );
        drop(merge_cancelled);
        if merge_lease_lost {
            return Err(anyhow!("Download task ownership was lost during segment merge"));
        }
        match merge_result {
            Ok(true) => {
                self.set_worker_state(id,generation,DownloadStatus::Paused,downloaded,Some(probe.total),None)?;
                return self.get(id)?.ok_or_else(||anyhow!("Download disappeared"));
            }
            Ok(false) => {}
            Err(error) => {
                self.set_worker_state(id,generation,DownloadStatus::Paused,downloaded,Some(probe.total),Some(error.to_string()))?;
                return Err(error);
            }
        }
        if cancelled() {
            self.set_worker_state(id,generation,DownloadStatus::Paused,probe.total,Some(probe.total),None)?;
            return self.get(id)?.ok_or_else(|| anyhow!("Download disappeared"));
        }
        if record.destination.exists() {
            self.set_worker_state(id,generation,
                DownloadStatus::Failed,
                probe.total,
                Some(probe.total),
                Some("Destination already exists".into()),
            )?;
            bail!("Destination already exists; refusing to overwrite");
        }
        self.ensure_worker_lease(id,generation)?;
        self.renew_download_lease(id,generation)?;
        self.set_worker_state(id,generation,DownloadStatus::Downloading,probe.total,Some(probe.total),Some("Finalizing download".into()))?;
        let install_result = self.with_worker_lease(id, generation, || {
            finalize_partial_without_overwrite(&whole, &record.destination)
                .map_err(anyhow::Error::from)
        });
        if let Err(error) = install_result {
            let already_exists = error.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists);
            let status = if already_exists { DownloadStatus::Failed } else { DownloadStatus::Paused };
            let _ = self.set_worker_state(id, generation, status, probe.total, Some(probe.total), Some(error.to_string()));
            return Err(error).with_context(|| format!("Unable to finalize {}", record.destination.display()));
        }
        self.set_worker_state(id,generation, DownloadStatus::Completed, probe.total, Some(probe.total), None)?;
        // Once Completed is committed no later worker can claim this task, so
        // deleting segment artifacts cannot race a resumed download.
        remove_segment_files(&whole);
        progress(DownloadProgress {
            downloaded_bytes: probe.total,
            total_bytes: Some(probe.total),
            speed_bytes_per_sec: 0,
            eta_seconds: Some(0),
        });
        self.get(id)?.ok_or_else(|| anyhow!("Download disappeared after transfer"))
    }

    fn probe_ranges(&self, url: &str) -> Result<Option<Probe>> {
        let response = self.client.get(url).header(RANGE, "bytes=0-0").send()?;
        if response.status() != reqwest::StatusCode::PARTIAL_CONTENT { return Ok(None); }
        let value = response.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
        let Some((start,end,Some(total))) = value.and_then(|v| parse_content_range(v).ok()) else { return Ok(None); };
        if start != 0 || end != 0 || total < 2 { return Ok(None); }
        let (validator_name,validator)=response_validator(response.headers())
            .map(|(name,value)|(Some(name),Some(value)))
            .unwrap_or((None,None));
        Ok(Some(Probe { total, validator_name, validator }))
    }

    fn ensure_segment_metadata(&self, id:i64, probe:&Probe, preferred_count:usize) -> Result<(usize,u64)> {
        ensure!(probe.total <= i64::MAX as u64, "Remote resource is too large for the download database");
        let conn=self.connection()?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS download_segment_meta (download_id INTEGER PRIMARY KEY,total_bytes INTEGER NOT NULL,segment_count INTEGER NOT NULL,validator_name TEXT,validator_value TEXT)")?;
        let old: Option<(i64,i64,Option<String>,Option<String>)> = conn.query_row(
            "SELECT total_bytes,segment_count,validator_name,validator_value FROM download_segment_meta WHERE download_id=?1",[id],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let validator_name=probe.validator_name.map(str::to_owned);
        let same_resource=old.as_ref().is_some_and(|previous|
            previous.0 == probe.total as i64
                && previous.2 == validator_name
                && previous.3 == probe.validator
        );
        if same_resource {
            let stored_count=old.as_ref().map(|value| value.1.max(1) as u64).unwrap_or(preferred_count as u64);
            // Preserve the original chunk width across connection-count changes.
            // Normalize old manifests created by versions that persisted empty tail slots.
            let chunk_len=probe.total.div_ceil(stored_count);
            let count=probe.total.div_ceil(chunk_len) as usize;
            if old.as_ref().is_some_and(|value| value.1 != count as i64) {
                conn.execute("UPDATE download_segment_meta SET segment_count=?1 WHERE download_id=?2",params![count as i64,id])?;
            }
            return Ok((count,chunk_len));
        }

        let record=self.get(id)?.ok_or_else(||anyhow!("Download task not found"))?;
        remove_segment_files(&partial_path(&record));
        conn.execute("INSERT INTO download_segment_meta(download_id,total_bytes,segment_count,validator_name,validator_value) VALUES (?1,?2,?3,?4,?5) ON CONFLICT(download_id) DO UPDATE SET total_bytes=excluded.total_bytes,segment_count=excluded.segment_count,validator_name=excluded.validator_name,validator_value=excluded.validator_value",
            params![id,probe.total as i64,preferred_count as i64,validator_name,probe.validator])?;
        let chunk_len=probe.total.div_ceil(preferred_count as u64);
        Ok((probe.total.div_ceil(chunk_len) as usize,chunk_len))
    }

    fn segment_bytes(&self,id:i64)->Result<u64>{
        let record=self.get(id)?.ok_or_else(||anyhow!("Download task not found"))?;
        let whole=partial_path(&record);
        let conn=self.connection()?;
        let count:usize=conn.query_row("SELECT segment_count FROM download_segment_meta WHERE download_id=?1",[id],|r|r.get::<_,i64>(0)).optional()?.unwrap_or(0).max(0) as usize;
        let mut total=0u64;
        for i in 0..count { if let Ok(m)=fs::metadata(segment_path(&whole,i)){total=total.saturating_add(m.len());} }
        Ok(total)
    }

    fn download_segment(&self,url:&str,path:&Path,range:SegmentRange,
        validator:Option<(&str,&str)>,stop:&AtomicBool,owner:Option<(i64,i64)>)->Result<u64>{
        if let Some((id,generation))=owner { self.ensure_worker_lease(id,generation)?; }
        let expected=range.end-range.start+1;
        let raw_existing=fs::metadata(path).map(|m|m.len()).unwrap_or(0);
        let existing = if raw_existing > expected {
            OpenOptions::new().write(true).open(path)?.set_len(0)?;
            0
        } else {
            raw_existing
        };
        if existing==expected{return Ok(existing);}
        let range_start=range.start+existing;
        let mut request=self.client.get(url).header(RANGE,format!("bytes={range_start}-{}",range.end));
        if let Some((_, value))=validator { request=request.header(IF_RANGE,value); }
        let mut response=request.send()?;
        ensure!(response.status()==reqwest::StatusCode::PARTIAL_CONTENT,"Server stopped honoring byte ranges");
        let content_range=response.headers().get(CONTENT_RANGE).and_then(|v|v.to_str().ok()).context("Missing Content-Range")?;
        let (actual_start,actual_end,actual_total)=parse_content_range(content_range)?;
        ensure!(actual_start==range_start && actual_end==range.end && actual_total==Some(range.total),"Range response does not match requested segment");
        let remaining = expected - existing;
        validate_segment_content_length(response.headers(), remaining)?;
        if let Some((validator_name,value))=validator {
            let header=if validator_name=="etag"{ETAG}else{LAST_MODIFIED};
            ensure!(single_header_value(response.headers(),&header)==Some(value),"Remote resource changed during segmented download");
        }
        let mut file=OpenOptions::new().create(true).append(true).open(path)?;
        let mut buffer=vec![0u8;BUFFER_SIZE];
        let mut written = existing;
        while !stop.load(Ordering::Acquire) {
            let n=match response.read(&mut buffer) {
                Ok(n)=>n,
                Err(_error) if stop.load(Ordering::Acquire) => {
                    file.flush()?;
                    file.sync_all()?;
                    return Ok(file.metadata()?.len());
                }
                Err(error)=>{
                    file.flush()?;
                    file.sync_all()?;
                    return Err(error.into());
                },
            };
            if n==0{break;}
            let next_written = written.checked_add(n as u64).context("Segment byte count overflow")?;
            ensure!(next_written <= expected, "Segment response exceeded the requested byte range");
            let wait={self.rate_limiter.lock().map_err(|_|anyhow!("Rate limiter unavailable"))?.reserve_delay(n,Instant::now())};
            let deadline=Instant::now()+wait;
            while Instant::now()<deadline {
                if stop.load(Ordering::Acquire){file.flush()?;file.sync_all()?;return Ok(file.metadata()?.len());}
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
            }
            if let Some((id,generation))=owner { self.ensure_worker_lease(id,generation)?; }
            if stop.load(Ordering::Acquire) { break; }
            file.write_all(&buffer[..n])?;
            written = next_written;
        }
        file.flush()?; file.sync_all()?;
        let size=file.metadata()?.len();
        ensure!(size<=expected,"Segment exceeded requested range");
        if !stop.load(Ordering::Acquire){ensure!(size==expected,"Segment response ended early");}
        Ok(size)
    }
}

fn wait_for_retry(stop:&AtomicBool,duration:Duration)->bool{
    let deadline=Instant::now()+duration;
    while !stop.load(Ordering::Acquire) && Instant::now()<deadline {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(20)));
    }
    stop.load(Ordering::Acquire)
}

fn chunk_layout(total: u64) -> (usize, u64) {
    const TARGET_CHUNK_BYTES: u64 = 8 * 1024 * 1024;
    const MAX_CHUNKS: usize = 8192;
    let desired = (total.div_ceil(TARGET_CHUNK_BYTES).min(MAX_CHUNKS as u64) as usize)
        .clamp(16, MAX_CHUNKS);
    // Never create empty ranges: for very small resources the chunk count
    // cannot exceed the number of bytes in the resource.
    let target_count = desired.min(usize::try_from(total).unwrap_or(usize::MAX)).max(1);
    let length = total.div_ceil(target_count as u64);
    // Ceiling division can make the last requested slot empty (for example,
    // 36 bytes / 16 target chunks => 3-byte chunks, only 12 are needed).
    // Persist only ranges that contain at least one byte.
    let count = total.div_ceil(length) as usize;
    (count, length)
}

fn segment_path(whole:&Path,index:usize)->PathBuf{
    whole.with_file_name(format!("{}.segment-{index:05}",whole.file_name().and_then(|v|v.to_str()).unwrap_or("download")))
}

fn install_merged_file(temp:&Path,whole:&Path,backup:&Path,had_previous:bool)->Result<()>{
    if had_previous {
        fs::rename(whole,backup).context("Unable to preserve the previous partial download")?;
    }
    if let Err(error)=fs::rename(temp,whole) {
        if had_previous {
            fs::rename(backup,whole).context("Merge failed and the previous partial could not be restored")?;
        }
        return Err(error).context("Unable to install merged download");
    }
    if had_previous {
        fs::remove_file(backup).context("Merged file is ready, but the previous partial backup could not be removed")?;
    }
    Ok(())
}

fn remove_segment_files(whole: &Path) {
    let Some(parent) = whole.parent() else { return; };
    let prefix = format!("{}.segment-", whole.file_name().and_then(|name| name.to_str()).unwrap_or("download"));
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

pub(super) fn single_header_value<'a>(headers:&'a reqwest::header::HeaderMap,name:&reqwest::header::HeaderName)->Option<&'a str>{
    let mut values=headers.get_all(name).iter();
    let value=values.next()?.to_str().ok()?;
    if values.next().is_some() { return None; }
    Some(value)
}

fn strong_etag(headers:&reqwest::header::HeaderMap)->Option<String>{
    let value=single_header_value(headers,&ETAG)?;
    if value.starts_with("W/") || !value.starts_with('"') || !value.ends_with('"') {
        return None;
    }
    Some(value.to_owned())
}

fn strong_last_modified(headers:&reqwest::header::HeaderMap)->Option<String>{
    let modified=single_header_value(headers,&LAST_MODIFIED)?;
    let date=single_header_value(headers,&reqwest::header::DATE)?;
    let modified=httpdate::parse_http_date(modified).ok()?;
    let date=httpdate::parse_http_date(date).ok()?;
    date.duration_since(modified).ok()
        .filter(|age|*age>=Duration::from_secs(60))?;
    Some(single_header_value(headers,&LAST_MODIFIED)?.to_owned())
}

pub(super) fn response_validator(headers:&reqwest::header::HeaderMap)->Option<(&'static str,String)>{
    strong_etag(headers).map(|value|("etag",value))
        .or_else(||strong_last_modified(headers).map(|value|("last_modified",value)))
}

fn validate_segment_content_length(headers:&reqwest::header::HeaderMap,remaining:u64)->Result<()>{
    if let Some(length)=parse_content_length(headers)? {
        ensure!(length==remaining,"Segment Content-Length does not match the requested byte range");
    }
    Ok(())
}

#[cfg(test)]
fn merge_segments(whole:&Path,count:usize,total:u64)->Result<()>{
    let mut never_cancel=||false;
    ensure!(!merge_segments_cancellable(whole,count,total,&mut never_cancel)?,"Merge cancelled");
    Ok(())
}

#[cfg(test)]
fn merge_segments_cancellable(
    whole:&Path,
    count:usize,
    total:u64,
    cancelled:&mut impl FnMut()->bool,
)->Result<bool>{
    let mut recover = |backup:&Path,whole:&Path,total:u64| recover_merge_backup(backup,whole,total);
    let mut install = |temp:&Path,whole:&Path,backup:&Path,had_previous:bool| {
        install_merged_file(temp,whole,backup,had_previous)
    };
    merge_segments_cancellable_with_callbacks(whole,count,total,cancelled,&mut recover,&mut install)
}

fn recover_merge_backup(backup:&Path,whole:&Path,total:u64)->Result<()> {
    if !backup.exists() { return Ok(()); }
    if whole.exists() && fs::metadata(whole)?.len()==total {
        // A crash may have happened after installing the new merged file
        // but before deleting its backup.
        fs::remove_file(backup)?;
    } else if !whole.exists() {
        // A crash may have happened after preserving the old partial
        // but before installing the completed merge.
        fs::rename(backup,whole)?;
    } else {
        bail!("A previous merge backup exists; refusing to overwrite recovery data");
    }
    Ok(())
}

fn merge_segments_cancellable_with_callbacks(
    whole:&Path,
    count:usize,
    total:u64,
    cancelled:&mut impl FnMut()->bool,
    recover:&mut impl FnMut(&Path,&Path,u64)->Result<()>,
    install:&mut impl FnMut(&Path,&Path,&Path,bool)->Result<()>,
)->Result<bool>{
    let temp=whole.with_extension("merge");
    let backup=whole.with_extension("merge-backup");
    let result=(||->Result<bool>{
        if cancelled() {
            let _=fs::remove_file(&temp);
            return Ok(true);
        }
        // A crash can occur after the merged file is installed but before
        // its backup is removed (or before the task state is committed).
        // Once recovery confirms that exact completed file, the segments may
        // already have been cleaned up; do not attempt to merge them again.
        let completed_install_was_pending = backup.exists()
            && whole.is_file()
            && fs::metadata(whole)?.len() == total;
        recover(&backup,whole,total)?;
        if completed_install_was_pending && !backup.exists() {
            return Ok(false);
        }
        let mut output=OpenOptions::new().create(true).write(true).truncate(true).open(&temp)?;
        let mut copied=0u64;
        let mut buffer=vec![0u8;BUFFER_SIZE];
        for index in 0..count {
            let mut input=fs::File::open(segment_path(whole,index)).with_context(||format!("Missing segment {index}"))?;
            loop {
                if cancelled() {
                    output.flush()?;
                    output.sync_all()?;
                    drop(output);
                    let _=fs::remove_file(&temp);
                    return Ok(true);
                }
                let read=input.read(&mut buffer)?;
                if read==0 { break; }
                copied=copied.checked_add(read as u64).context("Merged byte count overflow")?;
                ensure!(copied<=total,"Merged data exceeded the expected file size");
                output.write_all(&buffer[..read])?;
            }
        }
        output.flush()?;output.sync_all()?;
        ensure!(copied==total,"Merged file size mismatch");
        if cancelled() {
            drop(output);
            let _=fs::remove_file(&temp);
            return Ok(true);
        }
        drop(output);

        // The caller holds the SQLite immediate transaction while these
        // final renames run. A competing manager cannot claim a new generation
        // between the ownership check and replacement of the partial file.
        let had_previous=whole.exists();
        install(&temp,whole,&backup,had_previous)?;
        Ok(false)
    })();
    if result.is_err() { let _=fs::remove_file(&temp); }
    result
}

pub(super) fn cleanup_segment_files(record: &DownloadRecord) {
    let whole=partial_path(record);
    remove_segment_files(&whole);
    let _=fs::remove_file(whole.with_extension("merge"));
    let _=fs::remove_file(whole.with_extension("merge-backup"));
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
    fn segment_content_length_must_be_valid_and_match_remaining_range() {
        use reqwest::header::{HeaderMap, HeaderValue};
        let mut headers=HeaderMap::new();
        assert!(validate_segment_content_length(&headers,10).is_ok());
        headers.insert(CONTENT_LENGTH,HeaderValue::from_static("10"));
        assert!(validate_segment_content_length(&headers,10).is_ok());
        assert!(validate_segment_content_length(&headers,9).is_err());
        headers.insert(CONTENT_LENGTH,HeaderValue::from_static("not-a-number"));
        assert!(validate_segment_content_length(&headers,10).is_err());
        headers.insert(CONTENT_LENGTH,HeaderValue::from_static("-1"));
        assert!(validate_segment_content_length(&headers,10).is_err());
        headers.remove(CONTENT_LENGTH);
        headers.append(CONTENT_LENGTH,HeaderValue::from_static("10"));
        headers.append(CONTENT_LENGTH,HeaderValue::from_static("10"));
        assert!(validate_segment_content_length(&headers,10).is_err());
    }

    #[test]
    fn merge_recovers_backup_left_before_installing_new_file() {
        let dir=tempfile::tempdir().unwrap();
        let whole=dir.path().join("download.part");
        let backup=whole.with_extension("merge-backup");
        fs::write(&backup,b"old-partial").unwrap();
        fs::write(segment_path(&whole,0),b"new-complete").unwrap();
        merge_segments(&whole,1,12).unwrap();
        assert_eq!(fs::read(&whole).unwrap(),b"new-complete");
        assert!(!backup.exists());
    }

    #[test]
    fn merge_backup_recovery_requires_successful_ownership_callback() {
        let dir = tempfile::tempdir().unwrap();
        let whole = dir.path().join("download.part");
        let backup = whole.with_extension("merge-backup");
        fs::write(&backup, b"previous-partial").unwrap();
        let mut cancelled = || false;
        let mut recover = |_backup: &Path, _whole: &Path, _total: u64| -> Result<()> {
            bail!("worker lease lost")
        };
        let mut install = |_temp: &Path, _whole: &Path, _backup: &Path, _had_previous: bool| -> Result<()> {
            Ok(())
        };
        let result = merge_segments_cancellable_with_callbacks(
            &whole, 1, 12, &mut cancelled, &mut recover, &mut install,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&backup).unwrap(), b"previous-partial");
        assert!(!whole.exists());
        assert!(!whole.with_extension("merge").exists());
    }

    #[test]
    fn merge_cleans_backup_left_after_installing_new_file() {
        let dir=tempfile::tempdir().unwrap();
        let whole=dir.path().join("download.part");
        let backup=whole.with_extension("merge-backup");
        fs::write(&whole,b"new-complete").unwrap();
        fs::write(&backup,b"old-partial").unwrap();
        merge_segments(&whole,1,12).unwrap();
        assert_eq!(fs::read(&whole).unwrap(),b"new-complete");
        assert!(!backup.exists());
    }

    #[test]
    fn cancelling_merge_preserves_previous_partial_and_removes_temp() {
        let dir=tempfile::tempdir().unwrap();
        let whole=dir.path().join("download.part");
        fs::write(&whole,b"old-partial").unwrap();
        fs::write(segment_path(&whole,0),b"abc").unwrap();
        fs::write(segment_path(&whole,1),b"def").unwrap();
        let mut checks=0;
        let cancelled=merge_segments_cancellable(&whole,2,6,&mut ||{checks+=1;checks>=3}).unwrap();
        assert!(cancelled);
        assert_eq!(fs::read(&whole).unwrap(),b"old-partial");
        assert!(!whole.with_extension("merge").exists());
        assert!(segment_path(&whole,0).exists());
        assert!(segment_path(&whole,1).exists());
    }

    #[test]
    fn merge_failure_removes_temp_and_preserves_previous_partial() {
        let dir=tempfile::tempdir().unwrap();
        let whole=dir.path().join("download.part");
        fs::write(&whole,b"previous-partial").unwrap();
        let result=merge_segments(&whole,1,10);
        assert!(result.is_err());
        assert_eq!(fs::read(&whole).unwrap(),b"previous-partial");
        assert!(!whole.with_extension("merge").exists());
    }

    #[test]
    fn merge_replaces_previous_partial_only_after_complete_copy() {
        let dir=tempfile::tempdir().unwrap();
        let whole=dir.path().join("download.part");
        fs::write(&whole,b"old-partial").unwrap();
        fs::write(segment_path(&whole,0),b"new-complete").unwrap();
        merge_segments(&whole,1,12).unwrap();
        assert_eq!(fs::read(&whole).unwrap(),b"new-complete");
        assert!(!whole.with_extension("merge").exists());
        assert!(!whole.with_extension("merge-backup").exists());
    }

    #[test]
    fn retry_backoff_exits_promptly_after_cancellation() {
        let stop=Arc::new(AtomicBool::new(false));
        let cancel_signal=stop.clone();
        let canceller=std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel_signal.store(true,Ordering::Release);
        });
        let started=Instant::now();
        assert!(wait_for_retry(&stop,Duration::from_secs(5)));
        assert!(started.elapsed()<Duration::from_secs(1));
        canceller.join().unwrap();
    }

    #[test]
    fn segmented_cancellation_before_probe_does_not_claim_task() {
        let dir=tempfile::tempdir().unwrap();
        let output=dir.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let task=manager.enqueue("http://127.0.0.1:1/file.bin",&output).unwrap();
        let result=manager.run_segmented(task.id,SegmentDownloadOptions{connections:4},||true, |_|{}).unwrap();
        assert_eq!(result.status,DownloadStatus::Queued);
        assert_eq!(manager.get(task.id).unwrap().unwrap().status,DownloadStatus::Queued);
    }

    #[test]
    fn strong_etag_requires_a_single_quoted_non_weak_value() {
        use reqwest::header::{HeaderMap,HeaderValue,ETAG};
        let mut headers=HeaderMap::new();
        headers.insert(ETAG,HeaderValue::from_static("\"v1\""));
        assert_eq!(strong_etag(&headers).as_deref(),Some("\"v1\""));
        headers.insert(ETAG,HeaderValue::from_static("W/\"v1\""));
        assert!(strong_etag(&headers).is_none());
        headers.insert(ETAG,HeaderValue::from_static("v1"));
        assert!(strong_etag(&headers).is_none());
        headers.remove(ETAG);
        headers.append(ETAG,HeaderValue::from_static("\"v1\""));
        headers.append(ETAG,HeaderValue::from_static("\"v1\""));
        assert!(strong_etag(&headers).is_none());
    }

    #[test]
    fn last_modified_is_accepted_only_when_date_proves_strong_validator() {
        use reqwest::header::{HeaderMap,HeaderValue,DATE,LAST_MODIFIED};
        let mut headers=HeaderMap::new();
        headers.insert(DATE,HeaderValue::from_static("Sun, 06 Nov 1994 08:50:00 GMT"));
        headers.insert(LAST_MODIFIED,HeaderValue::from_static("Sun, 06 Nov 1994 08:48:59 GMT"));
        assert!(strong_last_modified(&headers).is_some());

        headers.insert(LAST_MODIFIED,HeaderValue::from_static("Sun, 06 Nov 1994 08:49:30 GMT"));
        assert!(strong_last_modified(&headers).is_none());
        headers.insert(LAST_MODIFIED,HeaderValue::from_static("Sun, 06 Nov 1994 08:51:00 GMT"));
        assert!(strong_last_modified(&headers).is_none());
        headers.insert(LAST_MODIFIED,HeaderValue::from_static("not-an-http-date"));
        assert!(strong_last_modified(&headers).is_none());
        headers.insert(LAST_MODIFIED,HeaderValue::from_static("Sun, 06 Nov 1994 08:48:00 GMT"));
        headers.append(LAST_MODIFIED,HeaderValue::from_static("Sun, 06 Nov 1994 08:48:00 GMT"));
        assert!(strong_last_modified(&headers).is_none());
        headers.remove(LAST_MODIFIED);
        headers.remove(DATE);
        headers.insert(LAST_MODIFIED,HeaderValue::from_static("Sun, 06 Nov 1994 08:48:00 GMT"));
        assert!(strong_last_modified(&headers).is_none());
        headers.insert(DATE,HeaderValue::from_static("Sun, 06 Nov 1994 08:50:00 GMT"));
        headers.append(DATE,HeaderValue::from_static("Sun, 06 Nov 1994 08:50:00 GMT"));
        assert!(strong_last_modified(&headers).is_none());
    }

    #[test]
    fn chunk_layout_keeps_multiple_work_items_per_worker() {
        let (count, length) = chunk_layout(36);
        assert_eq!(count, 12);
        assert_eq!(length, 3);
        assert_eq!(chunk_layout(4), (4, 1));
        let (large_count, large_length) = chunk_layout(64 * 1024 * 1024);
        assert_eq!(large_count, 16);
        assert_eq!(large_length, 4 * 1024 * 1024);
    }

    #[test]
    fn chunk_layout_covers_every_byte_exactly_once_without_empty_ranges() {
        for total in 1u64..=4096 {
            let (count, length) = chunk_layout(total);
            assert!(count > 0);
            assert!(length > 0);
            let mut next_start = 0u64;
            for index in 0..count {
                let start = index as u64 * length;
                let end_exclusive = (start + length).min(total);
                assert_eq!(start, next_start, "gap or overlap for total={total}, index={index}");
                assert!(end_exclusive > start, "empty range for total={total}, index={index}");
                next_start = end_exclusive;
            }
            assert_eq!(next_start, total, "incomplete coverage for total={total}");
        }
    }

    #[test]
    fn segmented_file_names_are_stable_and_distinct() {
        let base=Path::new("/tmp/.newtools-download-42.part");
        assert_ne!(segment_path(base,0),segment_path(base,1));
        assert!(segment_path(base,3).to_string_lossy().ends_with("part.segment-00003"));
    }
    #[test]
    fn merge_requires_every_byte_and_preserves_segment_order() {
        let dir=tempfile::tempdir().unwrap();
        let whole=dir.path().join("download.part");
        fs::write(segment_path(&whole,0),b"abc").unwrap();
        fs::write(segment_path(&whole,1),b"defg").unwrap();
        merge_segments(&whole,2,7).unwrap();
        assert_eq!(fs::read(&whole).unwrap(),b"abcdefg");
        assert!(merge_segments(&whole,2,8).is_err());
    }

    #[test]
    fn downloads_parallel_http_ranges_and_merges_in_order() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let body=b"0123456789abcdefghijklmnopqrstuvwxyz".to_vec();
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let expected=body.clone();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            // One HEAD filename probe, one byte-range capability probe, and
            // twelve non-empty chunks for the 36-byte test payload.
            for _ in 0..14 {
                let (stream,_)=accept_test_connection(&listener, deadline).unwrap();
                let mut reader=BufReader::new(stream);
                let mut request=String::new();
                loop {
                    let mut line=String::new();
                    if reader.read_line(&mut line).unwrap()==0 {break;}
                    if line=="\r\n" {break;}
                    request.push_str(&line);
                }
                if request.starts_with("HEAD ") {
                    let stream=reader.get_mut();
                    write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",expected.len()).unwrap();
                    continue;
                }
                let range=request.lines().find_map(|line| {
                    let (name,value)=line.split_once(':')?;
                    name.eq_ignore_ascii_case("range").then(|| value.trim().strip_prefix("bytes=").map(str::to_owned)).flatten()
                }).unwrap();
                let (start,end)=range.split_once('-').unwrap();
                let start=start.parse::<usize>().unwrap();
                let end=end.parse::<usize>().unwrap();
                let stream=reader.get_mut();
                let chunk=&expected[start..=end];
                write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",chunk.len(),start,end,expected.len()).unwrap();
                stream.write_all(chunk).unwrap();
            }
        });
        let dir=tempfile::tempdir().unwrap();
        let output=dir.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let task=manager.enqueue(&format!("http://{address}/payload.bin"),&output).unwrap();
        let result=manager.run_segmented(task.id,SegmentDownloadOptions::default(),||false, |_|{}).unwrap();
        server.join().unwrap();
        assert_eq!(result.status,DownloadStatus::Completed);
        assert_eq!(fs::read(result.destination).unwrap(),body);
    }


    #[test]
    fn resumes_a_segment_from_its_saved_byte_offset() {
        use std::io::{BufRead, BufReader, Write};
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
                if reader.read_line(&mut line).unwrap()==0 {break;}
                if line=="\r\n" {break;}
                request.push_str(&line);
            }
            assert!(request.to_ascii_lowercase().contains("range: bytes=3-9"));
            let body=b"3456789";
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Length: 7\r\nContent-Range: bytes 3-9/10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(body).unwrap();
        });
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("segment.part");
        fs::write(&path,b"012").unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let stop=AtomicBool::new(false);
        let size=manager.download_segment(&format!("http://{address}/file"),&path,SegmentRange{start:0,end:9,total:10},
            Some(("etag","\"v1\"")) ,&stop,None).unwrap();
        server.join().unwrap();
        assert_eq!(size,10);
        assert_eq!(fs::read(path).unwrap(),b"0123456789");
    }

    #[test]
    fn oversized_segment_is_reset_before_resuming() {
        use std::io::{BufRead, BufReader, Write};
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
                if reader.read_line(&mut line).unwrap()==0 {break;}
                if line=="\r\n" {break;}
                request.push_str(&line);
            }
            assert!(request.to_ascii_lowercase().contains("range: bytes=0-9"));
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nContent-Range: bytes 0-9/10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(b"0123456789").unwrap();
        });
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("oversized.part");
        fs::write(&path,b"this-segment-is-too-long").unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let stop=AtomicBool::new(false);
        let size=manager.download_segment(&format!("http://{address}/file"),&path,
            SegmentRange{start:0,end:9,total:10},Some(("etag","\"v1\"")) ,&stop,None).unwrap();
        server.join().unwrap();
        assert_eq!(size,10);
        assert_eq!(fs::read(path).unwrap(),b"0123456789");
    }

    #[test]
    fn rejects_segment_response_that_exceeds_requested_range_before_writing_extra_bytes() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut reader=BufReader::new(stream);
            loop {
                let mut line=String::new();
                if reader.read_line(&mut line).unwrap()==0 || line=="\r\n" { break; }
            }
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 206 Partial Content\r\nContent-Length: 20\r\nContent-Range: bytes 0-9/10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(b"0123456789abcdefghij").unwrap();
        });
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("oversized-response.part");
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let stop=AtomicBool::new(false);
        let result=manager.download_segment(&format!("http://{address}/file"),&path,
            SegmentRange{start:0,end:9,total:10},Some(("etag","\"v1\"")) ,&stop,None);
        server.join().unwrap();
        assert!(result.is_err());
        assert!(!path.exists() || fs::metadata(path).unwrap().len() <= 10);
    }

    #[test]
    fn caps_chunked_segment_body_when_content_length_is_absent() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let address=listener.local_addr().unwrap();
        let server=std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline=std::time::Instant::now()+std::time::Duration::from_secs(15);
            let (stream,_)=accept_test_connection(&listener, deadline).unwrap();
            let mut reader=BufReader::new(stream);
            loop {
                let mut line=String::new();
                if reader.read_line(&mut line).unwrap()==0 || line=="\r\n" { break; }
            }
            let stream=reader.get_mut();
            write!(stream,"HTTP/1.1 206 Partial Content\r\nTransfer-Encoding: chunked\r\nContent-Range: bytes 0-9/10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n").unwrap();
            write!(stream,"a\r\n0123456789\r\na\r\nabcdefghij\r\n0\r\n\r\n").unwrap();
        });
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("chunked-oversized.part");
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let stop=AtomicBool::new(false);
        let result=manager.download_segment(&format!("http://{address}/file"),&path,
            SegmentRange{start:0,end:9,total:10},Some(("etag","\"v1\"")) ,&stop,None);
        server.join().unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(),b"0123456789");
    }

    #[test]
    fn connection_setting_changes_preserve_existing_chunk_width_and_progress() {
        let dir=tempfile::tempdir().unwrap();
        let output=dir.path().join("output");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let task=manager.enqueue("https://example.test/archive.bin",&output).unwrap();
        let probe=Probe{total:36,validator_name:Some("etag"),validator:Some("\"v1\"".to_owned())};
        let (original_count,original_len)=manager.ensure_segment_metadata(task.id,&probe,8).unwrap();
        assert_eq!((original_count,original_len),(8,5));
        fs::write(segment_path(&partial_path(&task),0),b"abc").unwrap();

        // A later run may choose a different preferred count after settings change.
        let (resumed_count,resumed_len)=manager.ensure_segment_metadata(task.id,&probe,12).unwrap();
        assert_eq!((resumed_count,resumed_len),(8,5));
        assert_eq!(manager.segment_bytes(task.id).unwrap(),3);
    }

    #[test]
    fn changed_resource_validator_discards_old_segments() {
        let dir=tempfile::tempdir().unwrap();
        let output=dir.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let task=manager.enqueue("https://example.com/file.bin",&output).unwrap();
        let whole=partial_path(&task);
        let old=Probe{total:20,validator_name:Some("etag"),validator:Some("\"v1\"".into())};
        manager.ensure_segment_metadata(task.id,&old,4).unwrap();
        fs::write(segment_path(&whole,0),b"old-data").unwrap();
        let changed=Probe{total:20,validator_name:Some("etag"),validator:Some("\"v2\"".into())};
        manager.ensure_segment_metadata(task.id,&changed,4).unwrap();
        assert!(!segment_path(&whole,0).exists());
    }

    #[test]
    fn rejects_segment_counts_outside_supported_bounds() {
        let dir=tempfile::tempdir().unwrap();
        let output=dir.path().join("out");
        fs::create_dir(&output).unwrap();
        let manager=DownloadManager::open(dir.path().join("downloads.db")).unwrap();
        let task=manager.enqueue("http://127.0.0.1:1/file", &output).unwrap();
        assert!(manager.run_segmented(task.id,SegmentDownloadOptions{connections:1},||false, |_|{}).is_err());
        assert!(manager.run_segmented(task.id,SegmentDownloadOptions{connections:17},||false, |_|{}).is_err());
    }
}
