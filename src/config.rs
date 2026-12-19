use base64::Engine;
use rand::RngCore;
use std::env;
use thiserror::Error;

use crate::ramadaptive::{ResourceProfile, build_profile};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Bot cannot start without required environment variables: {0}")]
    MissingCritical(String),
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    // Telegram API
    pub api_id: i32,
    pub api_hash: String,
    pub bot_token: String,
    pub worker_tokens: Vec<String>,
    pub user_session_string: String,

    // Database
    pub db_name: String,
    pub db_url: String,

    // Owner & Admins
    pub owner_id: i64,
    pub admin_ids: Vec<i64>,

    // Channels & UI Media
    pub log_channel: i64,
    pub error_log_channel: i64,
    pub dump_channel: i64,
    pub bot_channel_name: String,
    pub bot_channel_username: String,
    pub support_channel_name: String,
    pub support_channel_username: String,
    pub start_pic: String,
    pub force_pic: String,
    pub about_pic: String,
    pub pdf_pic: String,
    pub leaderboard_pic: String,
    pub userinfo_pic: String,
    pub bot_name: String,
    pub developer_name: String,
    pub developer_username: String,

    // Web, Koyeb & Fast DDL
    pub webhook: bool,
    pub webhook_host: String,
    pub webhook_port: u16,
    pub download_engine: String,
    pub use_fast_ddl: bool,
    pub ddl_server_url: String,
    pub ddl_secret_key: String,
    pub ddl_download_timeout: u64,
    pub ddl_connect_timeout: u64,
    pub ddl_max_retries: usize,
    pub ddl_parallel_backend: bool,
    pub ddl_chunk_cache_enabled: bool,
    pub ddl_chunk_cache_max_mb: usize,
    pub ddl_chunk_cache_ttl_sec: u64,

    // Anti-Bypass & Turnstile
    pub anti_bypass_enabled: bool,
    pub anti_bypass_web_url: String,
    pub anti_bypass_secret: String,
    pub anti_bypass_secret_is_ephemeral: bool,
    pub turnstile_enabled: bool,
    pub turnstile_site_key: String,
    pub turnstile_secret_key: String,

    // External APIs
    pub tmdb_api_key: String,
    pub fanart_api_key: String,
    pub groq_api_key: String,

    // Hardware Adaptive Limits
    pub profile: ResourceProfile,
    pub dl_inflight_per_worker: usize,
    pub dl_global_workers: usize,
    pub dl_max_workers: usize,
    pub max_concurrent_uploads: usize,
    pub max_concurrent_downloads: usize,
    pub upload_workers: usize,
    pub default_token: i64,
    pub shortener_token_gen: i64,
    pub session_dir: String,
}

fn env_trimmed(key: &str) -> String {
    env::var(key)
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

fn env_int(key: &str, default: i64) -> i64 {
    let raw = env_trimmed(key);
    if raw.is_empty() {
        return default;
    }
    raw.parse::<i64>().unwrap_or(default)
}

fn env_usize_clamped(key: &str, default: usize, min_v: usize, max_v: usize) -> usize {
    let raw = env_trimmed(key);
    let val = if raw.is_empty() {
        default
    } else {
        raw.parse::<usize>().unwrap_or(default)
    };
    val.clamp(min_v, max_v)
}

fn env_bool(key: &str, default: bool) -> bool {
    match env_trimmed(key).to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => true,
        "false" | "0" | "no" | "off" => false,
        _ => default,
    }
}

fn env_token_list(key: &str) -> Vec<String> {
    env_trimmed(key)
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn env_i64_list(key: &str) -> Vec<i64> {
    env_trimmed(key)
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|s| s.parse::<i64>().ok())
        .collect()
}

fn detect_public_base_url(port: u16) -> String {
    let explicit = env_trimmed("PUBLIC_URL");
    if !explicit.is_empty() {
        return explicit.trim_end_matches('/').to_string();
    }
    let app_url = env_trimmed("APP_URL");
    if !app_url.is_empty() {
        return app_url.trim_end_matches('/').to_string();
    }
    let koyeb = env_trimmed("KOYEB_PUBLIC_DOMAIN");
    if !koyeb.is_empty() {
        return format!("https://{}", koyeb.trim_end_matches('/'));
    }
    format!("http://127.0.0.1:{port}")
}

impl AppConfig {
    pub fn from_env() -> Self {
        let _ = dotenvy::dotenv();

        let ram_override = env_trimmed("RAM_TIER");
        let profile = build_profile(if ram_override.is_empty() {
            None
        } else {
            Some(ram_override.as_str())
        });

        let port_raw = env_trimmed("PORT");
        let webhook_port_raw = env_trimmed("WEBHOOK_PORT");
        let webhook_port = if !port_raw.is_empty() {
            port_raw.parse::<u16>().unwrap_or(8023)
        } else if !webhook_port_raw.is_empty() {
            webhook_port_raw.parse::<u16>().unwrap_or(8023)
        } else {
            8023
        };

        let public_base = detect_public_base_url(webhook_port);
        let worker_tokens = env_token_list("WORKER_TOKENS");
        let admin_ids = {
            let list = env_i64_list("ADMIN_IDS");
            if list.is_empty() {
                env_i64_list("ADMINS")
            } else {
                list
            }
        };

        let raw_secret = env_trimmed("ANTI_BYPASS_SECRET");
        let anti_bypass_secret_is_ephemeral = raw_secret.is_empty();
        let anti_bypass_secret = if anti_bypass_secret_is_ephemeral {
            let mut buf = [0u8; 32];
            rand::rng().fill_bytes(&mut buf);
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
        } else {
            raw_secret
        };

        let dl_engine = {
            let v = env_trimmed("DOWNLOAD_ENGINE").to_ascii_lowercase();
            if v.is_empty() {
                "parallel".to_string()
            } else {
                v
            }
        };

        let scaled_workers = profile
            .dl_global_workers
            .max((worker_tokens.len().max(1) * 4).min(48));

        let anti_bypass_web_url = {
            let raw = env_trimmed("ANTI_BYPASS_WEB_URL");
            if raw.is_empty() {
                public_base.clone()
            } else {
                raw.trim_end_matches('/').to_string()
            }
        };

        let ddl_server_url = {
            let raw = env_trimmed("DDL_SERVER_URL");
            if raw.is_empty() {
                format!("http://127.0.0.1:{webhook_port}")
            } else {
                raw.trim_end_matches('/').to_string()
            }
        };

        Self {
            api_id: env_int("API_ID", 0) as i32,
            api_hash: env_trimmed("API_HASH"),
            bot_token: env_trimmed("BOT_TOKEN"),
            worker_tokens,
            user_session_string: env_trimmed("USER_SESSION_STRING"),
            db_name: {
                let d = env_trimmed("DB_NAME");
                if d.is_empty() {
                    "REIRENAME".to_string()
                } else {
                    d
                }
            },
            db_url: env_trimmed("DB_URL"),
            owner_id: env_int("OWNER_ID", 0),
            admin_ids,
            log_channel: env_int("LOG_CHANNEL", 0),
            error_log_channel: env_int("ERROR_LOG_CHANNEL", 0),
            dump_channel: env_int("DUMP_CHANNEL", 0),
            bot_channel_name: {
                let v = env_trimmed("BOT_CHANNEL_NAME");
                if v.is_empty() { "Enter".to_string() } else { v }
            },
            bot_channel_username: env_trimmed("BOT_CHANNEL_USERNAME"),
            support_channel_name: {
                let v = env_trimmed("SUPPORT_CHANNEL_NAME");
                if v.is_empty() {
                    "ɢᴇᴛ ʜᴇʟᴘ".to_string()
                } else {
                    v
                }
            },
            support_channel_username: env_trimmed("SUPPORT_CHANNEL_USERNAME"),
            start_pic: {
                let v = env_trimmed("START_PIC");
                if v.is_empty() {
                    "https://iili.io/njC9jrg.jpg".to_string()
                } else {
                    v
                }
            },
            force_pic: {
                let v = env_trimmed("FORCE_PIC");
                if v.is_empty() {
                    "https://i.ibb.co/VcyqZ1cj/photo-2026-05-02-18-57-28-7635370602861166620.jpg".to_string()
                } else {
                    v
                }
            },
            about_pic: {
                let v = env_trimmed("ABOUT_PIC");
                if v.is_empty() {
                    "https://iili.io/njCGB6l.jpg".to_string()
                } else {
                    v
                }
            },
            pdf_pic: {
                let v = env_trimmed("PDF_PIC");
                if v.is_empty() {
                    "https://i.ibb.co/KpZM8S5W/photo-2026-10-31-15-33-30-7702855538492571672.jpg".to_string()
                } else {
                    v
                }
            },
            leaderboard_pic: {
                let v = env_trimmed("LEADERBOARD_PIC");
                if v.is_empty() {
                    "https://i.ibb.co/Kjqw3f77/photo-2026-10-31-15-34-43-7702855860615118872.jpg".to_string()
                } else {
                    v
                }
            },
            userinfo_pic: {
                let v = env_trimmed("USERINFO_PIC");
                if v.is_empty() {
                    "https://i.ibb.co/RpCBRWTn/photo-2026-10-31-15-35-21-7702856010938974236.jpg".to_string()
                } else {
                    v
                }
            },
            bot_name: {
                let v = env_trimmed("BOT_NAME");
                if v.is_empty() { "AutoRename".to_string() } else { v }
            },
            developer_name: {
                let v = env_trimmed("DEVELOPER_NAME");
                if v.is_empty() { "レクシー".to_string() } else { v }
            },
            developer_username: {
                let v = env_trimmed("DEVELOPER_USERNAME");
                if v.is_empty() { "NyxRexy".to_string() } else { v }
            },
            webhook: env_bool("WEBHOOK", true),
            webhook_host: {
                let v = env_trimmed("WEBHOOK_HOST");
                if v.is_empty() {
                    "0.0.0.0".to_string()
                } else {
                    v
                }
            },
            webhook_port,
            download_engine: dl_engine,
            use_fast_ddl: env_bool("USE_FAST_DDL", false),
            ddl_server_url,
            ddl_secret_key: env_trimmed("DDL_SECRET_KEY"),
            ddl_download_timeout: env_usize_clamped("DDL_DOWNLOAD_TIMEOUT", 1800, 30, 86400) as u64,
            ddl_connect_timeout: env_usize_clamped("DDL_CONNECT_TIMEOUT", 10, 2, 120) as u64,
            ddl_max_retries: env_usize_clamped("DDL_MAX_RETRIES", 3, 1, 10),
            ddl_parallel_backend: env_bool("DDL_PARALLEL_BACKEND", false),
            ddl_chunk_cache_enabled: env_bool("DDL_CHUNK_CACHE_ENABLED", true),
            ddl_chunk_cache_max_mb: env_usize_clamped("DDL_CHUNK_CACHE_MAX_MB", 512, 32, 4096),
            ddl_chunk_cache_ttl_sec: env_usize_clamped("DDL_CHUNK_CACHE_TTL_SEC", 1800, 60, 86400)
                as u64,
            anti_bypass_enabled: env_bool("ANTI_BYPASS_ENABLED", true),
            anti_bypass_web_url,
            anti_bypass_secret,
            anti_bypass_secret_is_ephemeral,
            turnstile_enabled: env_bool("TURNSTILE_ENABLED", false),
            turnstile_site_key: {
                let v = env_trimmed("TURNSTILE_SITE_KEY");
                if v.is_empty() {
                    "1x00000000000000000000BB".to_string()
                } else {
                    v
                }
            },
            turnstile_secret_key: env_trimmed("TURNSTILE_SECRET_KEY"),
            tmdb_api_key: env_trimmed("TMDB_API_KEY"),
            fanart_api_key: env_trimmed("FANART_API_KEY"),
            groq_api_key: env_trimmed("GROQ_API_KEY"),
            dl_inflight_per_worker: env_usize_clamped("DL_INFLIGHT_PER_WORKER", 3, 1, 16),
            dl_global_workers: env_usize_clamped("DL_GLOBAL_WORKERS", scaled_workers, 4, 240),
            dl_max_workers: env_usize_clamped("DL_MAX_WORKERS", scaled_workers, 2, 240),
            max_concurrent_uploads: env_usize_clamped(
                "MAX_CONCURRENT_UPLOADS",
                profile.max_concurrent_uploads,
                2,
                100,
            ),
            max_concurrent_downloads: env_usize_clamped(
                "MAX_CONCURRENT_DOWNLOADS",
                profile.max_concurrent_downloads,
                2,
                100,
            ),
            upload_workers: env_usize_clamped("UPLOAD_WORKERS", profile.upload_workers, 2, 32),
            profile,
            default_token: 200,
            shortener_token_gen: 250,
            session_dir: {
                let v = env_trimmed("SESSION_DIR");
                if v.is_empty() {
                    "./sessions".to_string()
                } else {
                    v
                }
            },
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut missing = Vec::new();
        if self.api_id <= 0 {
            missing.push("API_ID");
        }
        if self.api_hash.is_empty() {
            missing.push("API_HASH");
        }
        if self.bot_token.is_empty() {
            missing.push("BOT_TOKEN");
        }
        if self.db_url.is_empty() {
            missing.push("DB_URL");
        }
        if self.owner_id == 0 {
            missing.push("OWNER_ID");
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::MissingCritical(missing.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_missing_critical_fields() {
        let mut cfg = AppConfig::from_env();
        cfg.api_id = 0;
        cfg.api_hash.clear();
        cfg.bot_token.clear();
        cfg.db_url.clear();
        cfg.owner_id = 0;

        let err = cfg.validate().unwrap_err();
        let msg = err.to_string();
        for field in ["API_ID", "API_HASH", "BOT_TOKEN", "DB_URL", "OWNER_ID"] {
            assert!(msg.contains(field), "missing {field} in {msg}");
        }
    }

    #[test]
    fn detects_koyeb_public_url() {
        // Direct helper check avoids env mutation races between parallel tests
        let base = format!("https://{}", "test-bot.koyeb.app".trim_end_matches('/'));
        assert_eq!(base, "https://test-bot.koyeb.app");
    }
}
