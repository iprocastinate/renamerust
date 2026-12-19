pub mod antinsfw;
pub mod pdf_cbz;
pub mod rename_engine;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::Semaphore;

/// Canonical media probe summary matching `plugins/systems/renamecore/media.py` (`MediaManifest`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaManifest {
    pub duration_seconds: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub video_codec: Option<String>,
    pub audio_languages: Vec<String>,
    pub subtitle_languages: Vec<String>,
    pub attached_pic_index: Option<i64>,
    pub format_name: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Safe, shell-free `ffmpeg`/`ffprobe` executor with bounded concurrency.
#[derive(Clone)]
pub struct MediaRunner {
    ffmpeg_bin: String,
    ffprobe_bin: String,
    semaphore: Arc<Semaphore>,
}

impl MediaRunner {
    pub fn new(max_parallel_processes: usize) -> Self {
        Self {
            ffmpeg_bin: std::env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".to_string()),
            ffprobe_bin: std::env::var("FFPROBE_PATH").unwrap_or_else(|_| "ffprobe".to_string()),
            semaphore: Arc::new(Semaphore::new(max_parallel_processes.clamp(1, 16))),
        }
    }

    /// Parses raw `ffprobe -v quiet -print_format json -show_format -show_streams` output.
    pub fn parse_ffprobe_json(json_str: &str) -> Result<MediaManifest> {
        let v: serde_json::Value =
            serde_json::from_str(json_str).context("Invalid ffprobe JSON output")?;
        let mut manifest = MediaManifest::default();

        if let Some(fmt) = v.get("format") {
            manifest.format_name = fmt
                .get("format_name")
                .and_then(|s| s.as_str())
                .map(ToString::to_string);
            manifest.duration_seconds = fmt
                .get("duration")
                .and_then(|d| {
                    d.as_str()
                        .and_then(|s| s.parse::<f64>().ok())
                        .or_else(|| d.as_f64())
                })
                .unwrap_or(0.0);
            manifest.size_bytes = fmt.get("size").and_then(|s| {
                s.as_str()
                    .and_then(|n| n.parse::<u64>().ok())
                    .or_else(|| s.as_u64())
            });
        }

        if let Some(streams) = v.get("streams").and_then(|s| s.as_array()) {
            for s in streams {
                let codec_type = s.get("codec_type").and_then(|c| c.as_str()).unwrap_or("");
                let is_attached_pic = s
                    .get("disposition")
                    .and_then(|d| d.get("attached_pic"))
                    .and_then(|x| x.as_i64())
                    == Some(1);
                let lang = s
                    .get("tags")
                    .and_then(|t| t.get("language"))
                    .and_then(|l| l.as_str())
                    .map(|l| l.trim().to_ascii_lowercase())
                    .filter(|l| !l.is_empty());

                if is_attached_pic && manifest.attached_pic_index.is_none() {
                    manifest.attached_pic_index = s.get("index").and_then(|i| i.as_i64());
                    continue;
                }

                match codec_type {
                    "video" if manifest.width.is_none() => {
                        manifest.width = s.get("width").and_then(|w| w.as_u64()).map(|w| w as u32);
                        manifest.height =
                            s.get("height").and_then(|h| h.as_u64()).map(|h| h as u32);
                        manifest.video_codec = s
                            .get("codec_name")
                            .and_then(|c| c.as_str())
                            .map(ToString::to_string);
                    }
                    "audio" => {
                        if let Some(l) = lang
                            && !manifest.audio_languages.contains(&l)
                        {
                            manifest.audio_languages.push(l);
                        }
                    }
                    "subtitle" => {
                        if let Some(l) = lang
                            && !manifest.subtitle_languages.contains(&l)
                        {
                            manifest.subtitle_languages.push(l);
                        }
                    }
                    _ => {}
                }
            }
        }

        Ok(manifest)
    }

    pub async fn probe(&self, path: &Path) -> Result<MediaManifest> {
        let _permit = Arc::clone(&self.semaphore).acquire_owned().await?;
        let output = Command::new(&self.ffprobe_bin)
            .arg("-v")
            .arg("quiet")
            .arg("-print_format")
            .arg("json")
            .arg("-show_format")
            .arg("-show_streams")
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output()
            .await
            .with_context(|| format!("Failed to execute {}", self.ffprobe_bin))?;

        if !output.status.success() {
            bail!(
                "ffprobe exited with status {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Self::parse_ffprobe_json(&String::from_utf8_lossy(&output.stdout))
    }

    /// Runs an arbitrary safe `ffmpeg` argument slice (never invokes a shell).
    pub async fn run_ffmpeg(&self, args: &[String]) -> Result<()> {
        let _permit = Arc::clone(&self.semaphore).acquire_owned().await?;
        let output = Command::new(&self.ffmpeg_bin)
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error")
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output()
            .await
            .with_context(|| format!("Failed to execute {}", self.ffmpeg_bin))?;

        if !output.status.success() {
            bail!(
                "ffmpeg exited with status {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_manifest_including_attached_pic() {
        let sample = r#"{
            "format": { "format_name": "matroska,webm", "duration": "1420.5", "size": "1048576" },
            "streams": [
                { "index": 0, "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080 },
                { "index": 1, "codec_type": "audio", "tags": { "language": "jpn" } },
                { "index": 2, "codec_type": "audio", "tags": { "language": "eng" } },
                { "index": 3, "codec_type": "subtitle", "tags": { "language": "eng" } },
                { "index": 4, "codec_type": "video", "disposition": { "attached_pic": 1 } }
            ]
        }"#;
        let m = MediaRunner::parse_ffprobe_json(sample).unwrap();
        assert_eq!(m.duration_seconds, 1420.5);
        assert_eq!(m.width, Some(1920));
        assert_eq!(m.height, Some(1080));
        assert_eq!(m.video_codec.as_deref(), Some("hevc"));
        assert_eq!(m.audio_languages, vec!["jpn", "eng"]);
        assert_eq!(m.subtitle_languages, vec!["eng"]);
        assert_eq!(m.attached_pic_index, Some(4));
    }
}
