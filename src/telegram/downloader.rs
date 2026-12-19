use anyhow::{Result, bail};
use dashmap::DashMap;
use grammers_client::{Client, InvocationError};
use grammers_tl_types as tl;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, Semaphore};
use tracing::{debug, info, warn};
use uuid::Uuid;

pub const TG_DOWNLOAD_CHUNK_SIZE: usize = 512 * 1024; // 512 KiB aligned MTProto chunk (fits within grammers Message::MAX_BODY_SIZE)

/// Sorted non-overlapping `[start, end)` byte intervals representing completed download coverage.
#[derive(Debug, Clone, Default)]
pub struct IntervalSet {
    intervals: Vec<(u64, u64)>,
}

impl IntervalSet {
    pub fn add(&mut self, start: u64, end: u64) {
        if end <= start {
            return;
        }
        let mut merged = Vec::with_capacity(self.intervals.len() + 1);
        let (mut cur_s, mut cur_e) = (start, end);
        let mut inserted = false;

        for &(s, e) in &self.intervals {
            if e < cur_s {
                merged.push((s, e));
            } else if s > cur_e {
                if !inserted {
                    merged.push((cur_s, cur_e));
                    inserted = true;
                }
                merged.push((s, e));
            } else {
                cur_s = cur_s.min(s);
                cur_e = cur_e.max(e);
            }
        }
        if !inserted {
            merged.push((cur_s, cur_e));
        }
        self.intervals = merged;
    }

    pub fn total_length(&self) -> u64 {
        self.intervals.iter().map(|(s, e)| e - s).sum()
    }

    pub fn is_complete(&self, expected_size: u64) -> bool {
        self.intervals == [(0, expected_size)] || (expected_size == 0 && self.intervals.is_empty())
    }

    pub fn missing_ranges(&self, expected_size: u64) -> Vec<(u64, u64)> {
        if expected_size == 0 {
            return Vec::new();
        }
        let mut missing = Vec::new();
        let mut cursor = 0_u64;
        for &(s, e) in &self.intervals {
            if s > cursor {
                missing.push((cursor, s.min(expected_size)));
            }
            cursor = cursor.max(e);
            if cursor >= expected_size {
                break;
            }
        }
        if cursor < expected_size {
            missing.push((cursor, expected_size));
        }
        missing
    }

    pub fn to_vec(&self) -> Vec<[u64; 2]> {
        self.intervals.iter().map(|&(s, e)| [s, e]).collect()
    }
}

#[derive(Serialize, Deserialize)]
struct ResumeStateJson {
    version: u32,
    size: u64,
    source_id: String,
    completed_ranges: Vec<[u64; 2]>,
    updated_at: u64,
}

/// Crash-durable `.partial.json` coverage tracker matching `plugins/systems/renamecore/download.py`.
pub struct CoverageTracker {
    state_path: PathBuf,
    expected_size: u64,
    source_id: String,
    intervals: Mutex<IntervalSet>,
    last_save: Mutex<Instant>,
}

impl CoverageTracker {
    pub fn new(state_path: PathBuf, expected_size: u64, source_id: String) -> Self {
        Self {
            state_path,
            expected_size,
            source_id,
            intervals: Mutex::new(IntervalSet::default()),
            last_save: Mutex::new(Instant::now()),
        }
    }

    pub async fn load_existing_state(&self, partial_path: &Path) -> bool {
        let Ok(meta) = tokio::fs::metadata(partial_path).await else {
            return false;
        };
        if meta.len() != self.expected_size {
            let _ = self.cleanup().await;
            return false;
        }
        let Ok(raw) = tokio::fs::read_to_string(&self.state_path).await else {
            return false;
        };
        let Ok(parsed) = serde_json::from_str::<ResumeStateJson>(&raw) else {
            let _ = self.cleanup().await;
            return false;
        };
        if (parsed.version != 1 && parsed.version != 2) || parsed.size != self.expected_size {
            let _ = self.cleanup().await;
            return false;
        }
        if !self.source_id.is_empty()
            && !parsed.source_id.is_empty()
            && parsed.source_id != self.source_id
        {
            let _ = self.cleanup().await;
            return false;
        }

        let mut set = IntervalSet::default();
        for [s, e] in parsed.completed_ranges {
            if e <= s || e > self.expected_size {
                let _ = self.cleanup().await;
                return false;
            }
            set.add(s, e);
        }
        *self.intervals.lock().await = set;
        true
    }

    pub async fn record_chunk(&self, start: u64, end: u64) {
        {
            let mut guard = self.intervals.lock().await;
            guard.add(start, end);
        }
        let should_save = {
            let mut last = self.last_save.lock().await;
            if last.elapsed() >= Duration::from_secs(2) {
                *last = Instant::now();
                true
            } else {
                false
            }
        };
        if should_save {
            let _ = self.save_state().await;
        }
    }

    pub async fn missing_ranges(&self) -> Vec<(u64, u64)> {
        self.intervals
            .lock()
            .await
            .missing_ranges(self.expected_size)
    }

    pub async fn covered_bytes(&self) -> u64 {
        self.intervals.lock().await.total_length()
    }

    pub async fn save_state(&self) -> Result<()> {
        let ranges = { self.intervals.lock().await.to_vec() };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let payload = ResumeStateJson {
            version: 2,
            size: self.expected_size,
            source_id: self.source_id.clone(),
            completed_ranges: ranges,
            updated_at: now,
        };
        let tmp = self
            .state_path
            .with_extension(format!("partial.tmp_{}", Uuid::new_v4().simple()));
        let serialized = serde_json::to_vec(&payload)?;
        tokio::fs::write(&tmp, serialized).await?;
        let _ = tokio::fs::remove_file(&self.state_path).await;
        tokio::fs::rename(&tmp, &self.state_path).await?;
        Ok(())
    }

    pub async fn cleanup(&self) -> Result<()> {
        let _ = tokio::fs::remove_file(&self.state_path).await;
        Ok(())
    }
}

/// Concurrent preallocated random-offset writer using OS `pwrite` (`write_all_at` on Unix,
/// `seek_write` on Windows) offloaded to Tokio's blocking pool without global seek races.
pub struct RandomAccessWriter {
    file: Arc<File>,
}

impl RandomAccessWriter {
    pub async fn open(partial_path: PathBuf, expected_size: u64) -> Result<Self> {
        if let Some(parent) = partial_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = tokio::task::spawn_blocking(move || -> Result<File> {
            let f = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&partial_path)?;
            if f.metadata()?.len() != expected_size {
                f.set_len(expected_size)?;
            }
            Ok(f)
        })
        .await??;

        Ok(Self {
            file: Arc::new(file),
        })
    }

    pub async fn write_at(&self, offset: u64, data: Vec<u8>) -> Result<()> {
        let f = Arc::clone(&self.file);
        tokio::task::spawn_blocking(move || -> Result<()> {
            write_exact_at(&f, &data, offset)?;
            Ok(())
        })
        .await??;
        Ok(())
    }

    pub async fn sync(&self) -> Result<()> {
        let f = Arc::clone(&self.file);
        tokio::task::spawn_blocking(move || -> Result<()> {
            f.sync_data()?;
            Ok(())
        })
        .await??;
        Ok(())
    }
}

#[cfg(windows)]
fn write_exact_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write returned 0 bytes",
            ));
        }
        buf = &buf[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_exact_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

static DC_AUTH_STATE: OnceLock<DashMap<(usize, i32), Arc<Mutex<bool>>>> = OnceLock::new();

/// Ensures authorization is exported from home DC and imported into `target_dc_id` once per `(worker, dc_id)`.
pub async fn ensure_dc_authorization(
    client: &Arc<Client>,
    home_dc_id: i32,
    target_dc_id: i32,
) -> Result<()> {
    if target_dc_id == home_dc_id {
        return Ok(());
    }
    let map = DC_AUTH_STATE.get_or_init(DashMap::new);
    let key = (Arc::as_ptr(client) as usize, target_dc_id);
    let lock = map
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(false)))
        .clone();

    let mut authorized = lock.lock().await;
    if *authorized {
        return Ok(());
    }

    for attempt in 0..2 {
        let exported = client
            .invoke(&tl::functions::auth::ExportAuthorization {
                dc_id: target_dc_id,
            })
            .await?;
        let tl::enums::auth::ExportedAuthorization::Authorization(auth) = exported;
        match client
            .invoke_in_dc(
                target_dc_id,
                &tl::functions::auth::ImportAuthorization {
                    id: auth.id,
                    bytes: auth.bytes,
                },
            )
            .await
        {
            Ok(_) => {
                *authorized = true;
                return Ok(());
            }
            Err(InvocationError::Rpc(rpc)) if rpc.name == "AUTH_BYTES_INVALID" && attempt == 0 => {
                warn!(target_dc_id, "Retrying auth.importAuthorization after AUTH_BYTES_INVALID");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Multi-worker pipelined MTProto `upload::GetFile` downloader preserving 1 MiB alignment,
/// `FloodWait` recovery, crash `.partial.json` resume, and cancellation.
#[allow(clippy::too_many_arguments)]
pub async fn download_mtproto_parallel<F>(
    workers: Vec<Arc<Client>>,
    location: tl::enums::InputFileLocation,
    dc_id: i32,
    home_dc_id: i32,
    expected_size: u64,
    destination: &Path,
    source_id: String,
    inflight_total: usize,
    cancel_flag: Option<Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, u64) + Send + 'static,
{
    if workers.is_empty() {
        bail!("No MTProto client available for download");
    }
    if expected_size == 0 {
        bail!("Cannot download zero-byte MTProto file");
    }

    let dl_started = Instant::now();
    let partial = destination.with_extension("part");
    let state_path = destination.with_extension("partial.json");
    let tracker = Arc::new(CoverageTracker::new(state_path, expected_size, source_id));

    let resumed = tracker.load_existing_state(&partial).await;
    if resumed {
        let covered = tracker.covered_bytes().await;
        info!(
            covered,
            total = expected_size,
            "Resuming partial MTProto download"
        );
    }

    let writer = Arc::new(RandomAccessWriter::open(partial.clone(), expected_size).await?);
    let missing = tracker.missing_ranges().await;

    // Split missing ranges into aligned 1 MiB chunk jobs
    let mut chunks: Vec<(u64, usize)> = Vec::new();
    for (s, e) in missing {
        let mut off = s;
        while off < e {
            let len = ((e - off) as usize).min(TG_DOWNLOAD_CHUNK_SIZE);
            chunks.push((off, len));
            off += len as u64;
        }
    }

    let effective_inflight = if workers.len() <= 1 {
        1
    } else {
        inflight_total.max(1)
    };
    let sem = Arc::new(Semaphore::new(effective_inflight));
    let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel::<u64>();
    let mut join_set = tokio::task::JoinSet::new();

    for (idx, (offset, _len)) in chunks.into_iter().enumerate() {
        if cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
        {
            join_set.abort_all();
            bail!("Download cancelled");
        }
        let permit = Arc::clone(&sem).acquire_owned().await?;
        let worker_idx = idx % workers.len();
        let worker = Arc::clone(&workers[worker_idx]);
        let loc = location.clone();
        let writer_ref = Arc::clone(&writer);
        let tracker_ref = Arc::clone(&tracker);
        let tx = prog_tx.clone();
        let cancel_ref = cancel_flag.clone();

        join_set.spawn(async move {
            let _permit = permit;
            ensure_dc_authorization(&worker, home_dc_id, dc_id).await?;

            let mut retries = 0_u32;
            let bytes = loop {
                if cancel_ref
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::Relaxed))
                {
                    bail!("Download cancelled");
                }
                let req = tl::functions::upload::GetFile {
                    precise: true,
                    cdn_supported: false,
                    location: loc.clone(),
                    offset: offset as i64,
                    limit: TG_DOWNLOAD_CHUNK_SIZE as i32,
                };
                match worker.invoke_in_dc(dc_id, &req).await {
                    Ok(tl::enums::upload::File::File(f)) => break f.bytes,
                    Ok(tl::enums::upload::File::CdnRedirect(_)) => {
                        bail!("CDN file redirect requires direct CDN handler");
                    }
                    Err(InvocationError::Rpc(rpc)) if rpc.name == "FLOOD_WAIT" => {
                        let wait = rpc.value.unwrap_or(3).min(60);
                        warn!(wait_sec = wait, "GetFile FLOOD_WAIT backoff");
                        tokio::time::sleep(Duration::from_secs(u64::from(wait) + 1)).await;
                    }
                    Err(e) if retries < 4 => {
                        retries += 1;
                        debug!(attempt = retries, error = %e, "Retrying GetFile chunk");
                        tokio::time::sleep(Duration::from_millis(300 * u64::from(retries))).await;
                    }
                    Err(e) => return Err(e.into()),
                }
            };

            let end = offset + bytes.len() as u64;
            writer_ref.write_at(offset, bytes).await?;
            tracker_ref.record_chunk(offset, end).await;
            let _ = tx.send(tracker_ref.covered_bytes().await);
            Ok::<(), anyhow::Error>(())
        });

        while let Some(res) = join_set.try_join_next() {
            res??;
        }
    }
    drop(prog_tx);

    let progress_task = tokio::spawn(async move {
        let mut last_emit = Instant::now() - Duration::from_secs(5);
        while let Some(done) = prog_rx.recv().await {
            if last_emit.elapsed() >= Duration::from_secs(1) || done >= expected_size {
                on_progress(done, expected_size);
                last_emit = Instant::now();
            }
        }
    });

    loop {
        if cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
        {
            join_set.abort_all();
            bail!("Download cancelled");
        }
        tokio::select! {
            next = join_set.join_next() => {
                match next {
                    Some(res) => res??,
                    None => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
    let _ = progress_task.await;

    writer.sync().await?;
    drop(writer);

    let _ = tokio::fs::remove_file(destination).await;
    tokio::fs::rename(&partial, destination).await?;
    tracker.cleanup().await?;
    let elapsed_s = dl_started.elapsed().as_secs_f64().max(0.001);
    let mb_s = (expected_size as f64 / (1024.0 * 1024.0)) / elapsed_s;
    info!(
        size_mb = format_args!("{:.2}", expected_size as f64 / (1024.0 * 1024.0)),
        elapsed_s = format_args!("{elapsed_s:.2}"),
        speed_mb_s = format_args!("{mb_s:.2}"),
        workers = workers.len(),
        inflight = effective_inflight,
        "MTProto download completed"
    );
    Ok(destination.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_set_merges_and_finds_gaps() {
        let mut set = IntervalSet::default();
        set.add(0, 1024);
        set.add(1024, 2048);
        set.add(4096, 8192);
        assert_eq!(set.total_length(), 6144);
        assert_eq!(set.missing_ranges(8192), vec![(2048, 4096)]);
        assert!(!set.is_complete(8192));
        set.add(2048, 4096);
        assert!(set.is_complete(8192));
    }

    #[tokio::test]
    async fn random_access_writer_and_coverage_tracker_resume() {
        let dir =
            std::env::temp_dir().join(format!("autorename_rs_pwrite_{}", Uuid::new_v4().simple()));
        let part = dir.join("video.part");
        let state = dir.join("video.partial.json");

        {
            let writer = RandomAccessWriter::open(part.clone(), 4096).await.unwrap();
            writer.write_at(2048, vec![b'B'; 2048]).await.unwrap();
            writer.write_at(0, vec![b'A'; 2048]).await.unwrap();
            writer.sync().await.unwrap();
        }

        let bytes = tokio::fs::read(&part).await.unwrap();
        assert_eq!(&bytes[..2048], &[b'A'; 2048]);
        assert_eq!(&bytes[2048..], &[b'B'; 2048]);

        let tracker = CoverageTracker::new(state.clone(), 4096, "src_1".to_string());
        tracker.record_chunk(0, 2048).await;
        tracker.save_state().await.unwrap();

        let tracker2 = CoverageTracker::new(state, 4096, "src_1".to_string());
        assert!(tracker2.load_existing_state(&part).await);
        assert_eq!(tracker2.missing_ranges().await, vec![(2048, 4096)]);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
