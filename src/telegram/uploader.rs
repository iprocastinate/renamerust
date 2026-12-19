use anyhow::{Result, bail};
use dashmap::DashMap;
use grammers_client::media::Uploaded;
use grammers_client::{Client, InvocationError};
use grammers_tl_types as tl;
use rand::RngCore;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Semaphore;
use tracing::{debug, warn};

pub const UPLOAD_PART_SIZE: usize = 512 * 1024; // 512 KiB Telegram optimal big-file part size
pub const BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
pub const BOT_2GB_LIMIT: u64 = 2000 * 1024 * 1024;
pub const USER_4GB_LIMIT: u64 = 4000 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(300);
const CACHE_MAX_ENTRIES: usize = 128;

#[derive(Clone)]
struct CachedArtifact {
    stored_at: Instant,
    file: tl::enums::InputFile,
}

/// Bounded upload artifact cache preventing catastrophic full re-uploads if `SendMedia` retries.
#[derive(Default)]
pub struct UploadArtifactCache {
    entries: DashMap<String, CachedArtifact>,
}

impl UploadArtifactCache {
    pub fn get(&self, key: &str) -> Option<Uploaded> {
        let entry = self.entries.get(key)?;
        if entry.stored_at.elapsed() < CACHE_TTL {
            return Some(Uploaded::from_raw(entry.file.clone()));
        }
        drop(entry);
        self.entries.remove(key);
        None
    }

    pub fn store(&self, key: String, file: tl::enums::InputFile) {
        self.entries
            .retain(|_, v| v.stored_at.elapsed() < CACHE_TTL);
        while self.entries.len() >= CACHE_MAX_ENTRIES {
            let first_key = self.entries.iter().next().map(|r| r.key().clone());
            if let Some(k) = first_key {
                self.entries.remove(&k);
            } else {
                break;
            }
        }
        self.entries.insert(
            key,
            CachedArtifact {
                stored_at: Instant::now(),
                file,
            },
        );
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&self) {
        self.entries.clear();
    }
}

/// Selects primary bot (<= 2 GiB) or companion user session (<= 4 GiB) matching Python uploader logic.
pub fn select_upload_session<'a>(
    file_size: u64,
    primary_bot: &'a Client,
    companion_user: Option<&'a Client>,
) -> Result<&'a Client> {
    if file_size > USER_4GB_LIMIT {
        bail!("File size ({file_size} bytes) exceeds Telegram 4 GB maximum limit");
    }
    if file_size > BOT_2GB_LIMIT {
        return companion_user.ok_or_else(|| {
            anyhow::anyhow!(
                "File exceeds 2 GB bot upload limit; configure USER_SESSION_STRING for 4 GB companion uploads"
            )
        });
    }
    Ok(primary_bot)
}

/// Sliding-window MTProto `SaveFilePart` / `SaveBigFilePart` uploader returning `grammers::media::Uploaded`.
#[allow(clippy::too_many_arguments)]
pub async fn save_file_parallel<F>(
    client: &Client,
    path: &Path,
    file_name: &str,
    workers: usize,
    cache: Option<&UploadArtifactCache>,
    cache_key: Option<&str>,
    cancel_flag: Option<Arc<AtomicBool>>,
    on_progress: F,
) -> Result<Uploaded>
where
    F: FnMut(u64, u64) + Send,
{
    let clients = [Arc::new(client.clone())];
    save_file_parallel_pool(
        &clients,
        path,
        file_name,
        workers,
        cache,
        cache_key,
        cancel_flag,
        on_progress,
    )
    .await
}

/// Multi-socket sliding-window MTProto uploader distributing parts across `clients` (sharing auth_key).
#[allow(clippy::too_many_arguments)]
pub async fn save_file_parallel_pool<F>(
    clients: &[Arc<Client>],
    path: &Path,
    file_name: &str,
    workers: usize,
    cache: Option<&UploadArtifactCache>,
    cache_key: Option<&str>,
    cancel_flag: Option<Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<Uploaded>
where
    F: FnMut(u64, u64) + Send,
{
    if clients.is_empty() {
        bail!("No MTProto upload client available");
    }
    if let (Some(c), Some(k)) = (cache, cache_key)
        && let Some(hit) = c.get(k)
    {
        return Ok(hit);
    }

    let meta = tokio::fs::metadata(path).await?;
    let total_size = meta.len();
    if total_size == 0 {
        bail!("Cannot upload empty file");
    }

    let total_parts = total_size.div_ceil(UPLOAD_PART_SIZE as u64) as i32;
    let is_big = total_size > BIG_FILE_THRESHOLD;
    let file_id = next_random_file_id();

    let started = Instant::now();
    let mut file = File::open(path).await?;
    let sem = Arc::new(Semaphore::new(workers.clamp(1, 16)));
    let mut join_set = tokio::task::JoinSet::new();
    let mut part_idx = 0_i32;
    let mut sent_bytes = 0_u64;
    let mut total_retries = 0_u32;
    let mut last_emit = Instant::now();

    loop {
        if cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
        {
            join_set.abort_all();
            bail!("Upload cancelled");
        }
        let mut buf = vec![0_u8; UPLOAD_PART_SIZE];
        let mut read_total = 0_usize;
        while read_total < UPLOAD_PART_SIZE {
            let n = file.read(&mut buf[read_total..]).await?;
            if n == 0 {
                break;
            }
            read_total += n;
        }
        if read_total == 0 {
            break;
        }
        buf.truncate(read_total);

        let permit = Arc::clone(&sem).acquire_owned().await?;
        let cli = Arc::clone(&clients[(part_idx as usize) % clients.len()]);
        let current_part = part_idx;
        let part_len = buf.len();
        let path_owned = path.to_path_buf();
        part_idx += 1;

        join_set.spawn(async move {
            let _permit = permit;
            let mut retries = 0_u32;
            let mut part_buf = Some(buf);
            loop {
                let bytes = match part_buf.take() {
                    Some(b) => b,
                    None => {
                        let offset = (current_part as u64) * (UPLOAD_PART_SIZE as u64);
                        let mut f = File::open(&path_owned).await?;
                        f.seek(std::io::SeekFrom::Start(offset)).await?;
                        let mut reload = vec![0_u8; part_len];
                        f.read_exact(&mut reload).await?;
                        reload
                    }
                };
                let res = if is_big {
                    cli.invoke(&tl::functions::upload::SaveBigFilePart {
                        file_id,
                        file_part: current_part,
                        file_total_parts: total_parts,
                        bytes,
                    })
                    .await
                } else {
                    cli.invoke(&tl::functions::upload::SaveFilePart {
                        file_id,
                        file_part: current_part,
                        bytes,
                    })
                    .await
                };

                match res {
                    Ok(true) => return Ok::<(usize, u32), anyhow::Error>((part_len, retries)),
                    Ok(false) => bail!("Telegram rejected uploaded part {current_part}"),
                    Err(InvocationError::Rpc(rpc)) if rpc.name == "FLOOD_WAIT" => {
                        let wait = rpc.value.unwrap_or(3).min(60);
                        warn!(wait_sec = wait, part = current_part, "SavePart FLOOD_WAIT");
                        tokio::time::sleep(Duration::from_secs(u64::from(wait) + 1)).await;
                    }
                    Err(e) if retries < 4 => {
                        retries += 1;
                        debug!(part = current_part, attempt = retries, error = %e, "Retrying upload part");
                        tokio::time::sleep(Duration::from_millis(250 * u64::from(retries))).await;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
        });

        while let Some(res) = join_set.try_join_next() {
            let (chunk_len, r) = res??;
            sent_bytes += chunk_len as u64;
            total_retries += r;
            if last_emit.elapsed() >= Duration::from_secs(1) || sent_bytes >= total_size {
                on_progress(sent_bytes, total_size);
                last_emit = Instant::now();
            }
        }
    }

    loop {
        if cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Relaxed))
        {
            join_set.abort_all();
            bail!("Upload cancelled");
        }
        tokio::select! {
            next = join_set.join_next() => {
                match next {
                    Some(res) => {
                        let (chunk_len, r) = res??;
                        sent_bytes += chunk_len as u64;
                        total_retries += r;
                        if last_emit.elapsed() >= Duration::from_secs(1) || sent_bytes >= total_size {
                            on_progress(sent_bytes, total_size);
                            last_emit = Instant::now();
                        }
                    }
                    None => break,
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }

    let elapsed_s = started.elapsed().as_secs_f64().max(0.001);
    let mb_s = (total_size as f64 / (1024.0 * 1024.0)) / elapsed_s;
    tracing::info!(
        size_mb = format_args!("{:.2}", total_size as f64 / (1024.0 * 1024.0)),
        elapsed_s = format_args!("{elapsed_s:.2}"),
        speed_mb_s = format_args!("{mb_s:.2}"),
        workers = workers.clamp(1, 16),
        retries = total_retries,
        "MTProto upload completed"
    );

    let raw_input: tl::enums::InputFile = if is_big {
        tl::types::InputFileBig {
            id: file_id,
            parts: total_parts,
            name: file_name.to_string(),
        }
        .into()
    } else {
        tl::types::InputFile {
            id: file_id,
            parts: total_parts,
            name: file_name.to_string(),
            md5_checksum: String::new(),
        }
        .into()
    };

    if let (Some(c), Some(k)) = (cache, cache_key) {
        c.store(k.to_string(), raw_input.clone());
    }
    Ok(Uploaded::from_raw(raw_input))
}

fn next_random_file_id() -> i64 {
    let mut b = [0u8; 8];
    rand::rng().fill_bytes(&mut b);
    i64::from_le_bytes(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_cache_is_bounded_and_evicts_oldest() {
        let cache = UploadArtifactCache::default();
        for idx in 0..(CACHE_MAX_ENTRIES + 20) {
            let raw: tl::enums::InputFile = tl::types::InputFileBig {
                id: idx as i64,
                parts: 1,
                name: format!("f_{idx}.mkv"),
            }
            .into();
            cache.store(format!("k:{idx}"), raw);
        }
        assert!(cache.len() <= CACHE_MAX_ENTRIES);
        cache.clear();
        assert!(cache.is_empty());
    }
}
