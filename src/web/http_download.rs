use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, HeaderMap, HeaderName, HeaderValue, RANGE};
use reqwest::{Client, Url, redirect::Policy};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;
use tokio::fs::{self, OpenOptions};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum HttpDownloadError {
    #[error("Expected an HTTP(S) URL without credentials or a fragment")]
    InvalidUrl,
    #[error("Invalid download parameters: {0}")]
    InvalidArgument(String),
    #[error("HTTP download cancelled")]
    Cancelled,
    #[error("HTTP download failed: {0}")]
    Transfer(String),
}

#[derive(Debug, Clone)]
pub struct DownloadPolicy {
    pub attempts: usize,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub retry_base_delay: Duration,
    pub max_retry_delay: Duration,
    pub max_connections_per_host: usize,
    pub progress_interval: Duration,
}

impl Default for DownloadPolicy {
    fn default() -> Self {
        Self {
            attempts: 3,
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            retry_base_delay: Duration::from_millis(500),
            max_retry_delay: Duration::from_secs(10),
            max_connections_per_host: 8,
            progress_interval: Duration::from_secs(1),
        }
    }
}

pub fn validate_http_url(raw: &str) -> Result<Url, HttpDownloadError> {
    if raw.is_empty() || raw.bytes().any(|b| b <= 32 || b == 127) {
        return Err(HttpDownloadError::InvalidUrl);
    }
    let url = Url::parse(raw).map_err(|_| HttpDownloadError::InvalidUrl)?;
    if (url.scheme() != "http" && url.scheme() != "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(HttpDownloadError::InvalidUrl);
    }
    Ok(url)
}

#[derive(Clone)]
pub struct HttpFileDownloader {
    client: Client,
    policy: DownloadPolicy,
}

impl HttpFileDownloader {
    pub fn new(policy: DownloadPolicy) -> Result<Self, HttpDownloadError> {
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(policy.connect_timeout)
            .read_timeout(policy.read_timeout)
            .pool_max_idle_per_host(policy.max_connections_per_host)
            .build()
            .map_err(|e| HttpDownloadError::Transfer(e.to_string()))?;
        Ok(Self { client, policy })
    }

    pub async fn download<F>(
        &self,
        raw_url: &str,
        destination: &Path,
        expected_size: u64,
        extra_headers: &[(String, String)],
        cancel_flag: Option<Arc<AtomicBool>>,
        mut on_progress: F,
    ) -> Result<PathBuf, HttpDownloadError>
    where
        F: FnMut(u64, u64) + Send,
    {
        let url = validate_http_url(raw_url)?;
        if expected_size == 0 {
            return Err(HttpDownloadError::InvalidArgument(
                "expected_size must be positive".to_string(),
            ));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .await
                .map_err(|e| HttpDownloadError::Transfer(e.to_string()))?;
        }

        let fname = destination
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin");
        let partial =
            destination.with_file_name(format!(".{fname}.{}.part", Uuid::new_v4().simple()));

        let mut base_headers = HeaderMap::new();
        for (k, v) in extra_headers {
            if !k.eq_ignore_ascii_case("accept-encoding")
                && let (Ok(hk), Ok(hv)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                )
            {
                base_headers.insert(hk, hv);
            }
        }
        base_headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));

        let res = self
            .run_attempts(
                &url,
                &partial,
                destination,
                expected_size,
                &base_headers,
                cancel_flag,
                &mut on_progress,
            )
            .await;

        let _ = fs::remove_file(&partial).await;
        res
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_attempts<F>(
        &self,
        url: &Url,
        partial: &Path,
        destination: &Path,
        expected_size: u64,
        base_headers: &HeaderMap,
        cancel_flag: Option<Arc<AtomicBool>>,
        on_progress: &mut F,
    ) -> Result<PathBuf, HttpDownloadError>
    where
        F: FnMut(u64, u64) + Send,
    {
        for attempt in 0..self.policy.attempts {
            if is_cancelled(&cancel_flag) {
                return Err(HttpDownloadError::Cancelled);
            }

            match self
                .single_attempt(
                    url,
                    partial,
                    expected_size,
                    base_headers,
                    &cancel_flag,
                    on_progress,
                )
                .await
            {
                Ok(()) => {
                    if is_cancelled(&cancel_flag) {
                        return Err(HttpDownloadError::Cancelled);
                    }
                    let _ = fs::remove_file(destination).await;
                    fs::rename(partial, destination)
                        .await
                        .map_err(|e| HttpDownloadError::Transfer(e.to_string()))?;
                    return Ok(destination.to_path_buf());
                }
                Err(AttemptErr::Fatal(e)) => return Err(e),
                Err(AttemptErr::Retryable(msg)) => {
                    if attempt + 1 >= self.policy.attempts {
                        return Err(HttpDownloadError::Transfer(format!(
                            "HTTP download failed after bounded retries: {msg}"
                        )));
                    }
                    let mult = 1_u32 << attempt.min(10);
                    let delay = self
                        .policy
                        .retry_base_delay
                        .saturating_mul(mult)
                        .min(self.policy.max_retry_delay);
                    tokio::time::sleep(delay).await;
                }
            }
        }
        Err(HttpDownloadError::Transfer(
            "Exhausted attempts".to_string(),
        ))
    }

    async fn single_attempt<F>(
        &self,
        url: &Url,
        partial: &Path,
        expected_size: u64,
        base_headers: &HeaderMap,
        cancel_flag: &Option<Arc<AtomicBool>>,
        on_progress: &mut F,
    ) -> Result<(), AttemptErr>
    where
        F: FnMut(u64, u64) + Send,
    {
        let mut offset = 0_u64;
        if let Ok(meta) = fs::metadata(partial).await {
            let sz = meta.len();
            if sz > 0 && sz < expected_size {
                offset = sz;
            } else if sz >= expected_size {
                let _ = fs::remove_file(partial).await;
            }
        }

        let mut req_headers = base_headers.clone();
        if offset > 0
            && let Ok(hv) = HeaderValue::from_str(&format!("bytes={offset}-"))
        {
            req_headers.insert(RANGE, hv);
        }

        let mut resp = self
            .client
            .get(url.clone())
            .headers(req_headers)
            .send()
            .await
            .map_err(|e| AttemptErr::Retryable(e.to_string()))?;

        let status = resp.status().as_u16();
        if matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504) {
            return Err(AttemptErr::Retryable(format!("Temporary status {status}")));
        }
        if status == 416 {
            let _ = fs::remove_file(partial).await;
            return Err(AttemptErr::Retryable(
                "Range 416; reset partial".to_string(),
            ));
        }
        if status != 200 && status != 206 {
            return Err(AttemptErr::Fatal(HttpDownloadError::Transfer(format!(
                "Unexpected HTTP status {status}"
            ))));
        }

        let (append_mode, mut received) = if status == 206 && offset > 0 {
            if let Some(cr) = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                && !validate_content_range(cr, offset, expected_size)
            {
                let _ = fs::remove_file(partial).await;
                return Err(AttemptErr::Retryable("Invalid Content-Range".to_string()));
            }
            if let Some(cl) = resp.content_length()
                && cl != expected_size - offset
            {
                let _ = fs::remove_file(partial).await;
                return Err(AttemptErr::Retryable(
                    "Partial Content-Length mismatch".to_string(),
                ));
            }
            (true, offset)
        } else {
            if let Some(cl) = resp.content_length()
                && cl != expected_size
            {
                return Err(AttemptErr::Retryable(
                    "Content-Length differs from expected size".to_string(),
                ));
            }
            (false, 0_u64)
        };

        let mut file = if append_mode {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(partial)
                .await
        } else {
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(partial)
                .await
        }
        .map_err(|e| AttemptErr::Fatal(HttpDownloadError::Transfer(e.to_string())))?;

        on_progress(received, expected_size);
        let mut last_emit = std::time::Instant::now();

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| AttemptErr::Retryable(e.to_string()))?
        {
            if is_cancelled(cancel_flag) {
                return Err(AttemptErr::Fatal(HttpDownloadError::Cancelled));
            }
            received = received.saturating_add(chunk.len() as u64);
            if received > expected_size {
                return Err(AttemptErr::Retryable(
                    "Download exceeded expected size".to_string(),
                ));
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| AttemptErr::Fatal(HttpDownloadError::Transfer(e.to_string())))?;
            if last_emit.elapsed() >= self.policy.progress_interval {
                on_progress(received, expected_size);
                last_emit = std::time::Instant::now();
            }
        }

        file.flush()
            .await
            .map_err(|e| AttemptErr::Fatal(HttpDownloadError::Transfer(e.to_string())))?;

        if received != expected_size {
            return Err(AttemptErr::Retryable(format!(
                "Truncated stream: received {received} of {expected_size}"
            )));
        }
        on_progress(received, expected_size);
        Ok(())
    }
}

enum AttemptErr {
    Retryable(String),
    Fatal(HttpDownloadError),
}

fn is_cancelled(flag: &Option<Arc<AtomicBool>>) -> bool {
    flag.as_ref().is_some_and(|f| f.load(Ordering::Relaxed))
}

fn validate_content_range(header: &str, expected_offset: u64, expected_total: u64) -> bool {
    let Some((unit, spec)) = header.trim().split_once(char::is_whitespace) else {
        return false;
    };
    if !unit.eq_ignore_ascii_case("bytes") {
        return false;
    }
    let Some((span, total_part)) = spec.trim().split_once('/') else {
        return false;
    };
    let Some((start_str, _end_str)) = span.split_once('-') else {
        return false;
    };
    let Ok(start) = start_str.parse::<u64>() else {
        return false;
    };
    if start != expected_offset {
        return false;
    }
    if total_part != "*" {
        let Ok(tot) = total_part.parse::<u64>() else {
            return false;
        };
        if tot != expected_total {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap as AxumHeaders, StatusCode},
        response::Response,
        routing::get,
    };
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn url_validation_matches_security_policy() {
        assert!(validate_http_url("https://example.com/dl/1/2?key=k").is_ok());
        assert!(validate_http_url("ftp://example.com/f").is_err());
        assert!(validate_http_url("https://user:pass@example.com/f").is_err());
        assert!(validate_http_url("https://example.com/f#frag").is_err());
        assert!(validate_http_url("https://example.com/has space").is_err());
    }

    #[tokio::test]
    async fn downloads_and_resumes_over_loopback_http_206() {
        let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        let payload_len = payload.len();
        let cut = 96 * 1024;
        let attempts = Arc::new(AtomicUsize::new(0));

        let shared_payload = Arc::new(payload);
        let shared_attempts = Arc::clone(&attempts);

        let app = Router::new().route(
            "/resume.bin",
            get(move |headers: AxumHeaders| {
                let data = Arc::clone(&shared_payload);
                let ctr = Arc::clone(&shared_attempts);
                async move {
                    let call = ctr.fetch_add(1, Ordering::SeqCst);
                    if call == 0 {
                        // Flush first_chunk on wire, pause briefly, then abort stream mid-transfer
                        let first_chunk = data[..cut].to_vec();
                        let (tx, rx) =
                            tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(2);
                        tokio::spawn(async move {
                            let _ = tx.send(Ok(bytes::Bytes::from(first_chunk))).await;
                            tokio::time::sleep(Duration::from_millis(25)).await;
                            let _ = tx
                                .send(Err(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    "simulated mid-stream disconnect",
                                )))
                                .await;
                        });
                        let stream = futures::stream::unfold(rx, |mut rx| async move {
                            rx.recv().await.map(|item| (item, rx))
                        });
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("Content-Length", payload_len.to_string())
                            .body(Body::from_stream(stream))
                            .unwrap()
                    } else if let Some(rng) = headers.get("range").and_then(|v| v.to_str().ok()) {
                        let start: usize = rng
                            .trim_start_matches("bytes=")
                            .trim_end_matches('-')
                            .parse()
                            .unwrap();
                        let slice = data[start..].to_vec();
                        Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(
                                "Content-Range",
                                format!("bytes {start}-{}/{payload_len}", payload_len - 1),
                            )
                            .header("Content-Length", slice.len().to_string())
                            .body(Body::from(slice))
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .body(Body::empty())
                            .unwrap()
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await });

        let dir =
            std::env::temp_dir().join(format!("autorename_rs_dl_{}", Uuid::new_v4().simple()));
        let dest = dir.join("out.bin");

        let downloader = HttpFileDownloader::new(DownloadPolicy {
            retry_base_delay: Duration::from_millis(20),
            ..Default::default()
        })
        .unwrap();

        let out = downloader
            .download(
                &format!("http://127.0.0.1:{port}/resume.bin"),
                &dest,
                payload_len as u64,
                &[],
                None,
                |_, _| {},
            )
            .await
            .expect("resumed download succeeds");

        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let written = tokio::fs::read(&out).await.unwrap();
        assert_eq!(written.len(), payload_len);
        assert_eq!(written[0], 0);
        assert_eq!(written[cut], (cut % 251) as u8);

        let _ = tokio::fs::remove_dir_all(&dir).await;
        srv.abort();
    }
}
