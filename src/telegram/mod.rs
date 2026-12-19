pub mod access;
pub mod downloader;
pub mod listener;
pub mod pyro_session;
pub mod router;
pub mod uploader;

use anyhow::Result;
use grammers_client::Client;
use grammers_mtsender::{SenderPool, UpdatesConfiguration};
use grammers_session::storages::MemorySession;
use grammers_session::updates::UpdatesLike;
use std::sync::Arc;
use tokio::sync::mpsc::Receiver;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::telegram::listener::InputListener;
use crate::telegram::pyro_session::{decode_pyrogram_session_string, into_grammers_memory_session};
use crate::telegram::uploader::UploadArtifactCache;

/// Active Telegram MTProto cluster: primary interactive bot, multi-token download worker swarm,
/// optional 4GB companion user client, and shared upload artifact cache.
pub struct TelegramCluster {
    pub primary: Arc<Client>,
    pub primary_updates: Receiver<UpdatesLike>,
    pub upload_pool: Vec<Arc<Client>>,
    pub workers: Vec<Arc<Client>>,
    pub companion: Option<Arc<Client>>,
    pub listener: Arc<InputListener>,
    pub upload_cache: Arc<UploadArtifactCache>,
    pub home_dc_id: i32,
    runners: Vec<JoinHandle<()>>,
}

impl TelegramCluster {
    pub async fn connect(cfg: &AppConfig, db_session_str: Option<&str>) -> Result<Self> {
        let mut runners = Vec::new();

        // 1. Primary interactive bot
        let primary_session = Arc::new(MemorySession::default());
        let SenderPool {
            runner,
            updates,
            handle,
        } = SenderPool::new(Arc::clone(&primary_session), cfg.api_id);
        let primary = Client::new(handle);
        runners.push(tokio::spawn(async move {
            runner.run().await;
        }));

        if !primary.is_authorized().await? {
            primary.bot_sign_in(&cfg.bot_token, &cfg.api_hash).await?;
        }
        let me = primary.get_me().await?;
        info!(bot_id = me.raw.id(), "Primary MTProto bot authenticated");

        let home_dc_id =
            grammers_session::Session::home_dc_id(primary_session.as_ref()).unwrap_or(2);
        let primary = Arc::new(primary);

        // 1b. Parallel TCP upload sockets sharing the same authenticated primary_session auth_key
        // Bounded by RAM tier to avoid saturating 512MB vCPU with excessive concurrent AES-IGE encryption
        let extra_sockets = if cfg.profile.detected_ram_mb < 2048 { 1 } else { 3 };
        let mut upload_pool = vec![Arc::clone(&primary)];
        for _ in 0..extra_sockets {
            let SenderPool {
                runner: u_runner,
                handle: u_handle,
                ..
            } = SenderPool::new(Arc::clone(&primary_session), cfg.api_id);
            runners.push(tokio::spawn(async move {
                u_runner.run().await;
            }));
            upload_pool.push(Arc::new(Client::new(u_handle)));
        }
        info!(upload_sockets = upload_pool.len(), "MTProto parallel upload socket pool ready");

        // 2. Multi-bot worker swarm (`WORKER_TOKENS`)
        let mut workers = Vec::new();
        for (idx, tok) in cfg.worker_tokens.iter().enumerate() {
            let s = Arc::new(MemorySession::default());
            let SenderPool {
                runner: w_runner,
                handle: w_handle,
                ..
            } = SenderPool::new(Arc::clone(&s), cfg.api_id);
            let worker = Client::new(w_handle);
            let r_handle = tokio::spawn(async move {
                w_runner.run().await;
            });

            match worker.bot_sign_in(tok, &cfg.api_hash).await {
                Ok(_) => {
                    workers.push(Arc::new(worker));
                    runners.push(r_handle);
                }
                Err(err) => {
                    r_handle.abort();
                    warn!(worker_index = idx, error = %err, "Skipping failed WORKER_TOKEN");
                }
            }
        }
        if workers.is_empty() {
            workers.push(Arc::clone(&primary));
        }
        info!(
            worker_count = workers.len(),
            "MTProto transfer worker pool ready"
        );

        // 3. Optional 4 GB companion user session (`USER_SESSION_STRING`)
        let session_str = db_session_str
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&cfg.user_session_string);
        let companion = if !session_str.trim().is_empty() {
            match decode_pyrogram_session_string(session_str) {
                Ok(decoded) => match into_grammers_memory_session(&decoded).await {
                    Ok(mem_session) => {
                        let s_arc = Arc::new(mem_session);
                        let SenderPool {
                            runner: c_runner,
                            handle: c_handle,
                            ..
                        } = SenderPool::new(s_arc, cfg.api_id);
                        let comp_client = Client::new(c_handle);
                        runners.push(tokio::spawn(async move {
                            c_runner.run().await;
                        }));
                        info!(
                            user_id = decoded.user_id,
                            "4GB companion user client attached"
                        );
                        Some(Arc::new(comp_client))
                    }
                    Err(e) => {
                        warn!(error = %e, "Failed to hydrate grammers session from USER_SESSION_STRING");
                        None
                    }
                },
                Err(e) => {
                    warn!(error = %e, "Failed to decode Pyrogram USER_SESSION_STRING");
                    None
                }
            }
        } else {
            None
        };

        Ok(Self {
            primary,
            primary_updates: updates,
            upload_pool,
            workers,
            companion,
            listener: Arc::new(InputListener::new()),
            upload_cache: Arc::new(UploadArtifactCache::default()),
            home_dc_id,
            runners,
        })
    }

    pub fn update_stream_config() -> UpdatesConfiguration {
        UpdatesConfiguration { catch_up: false }
    }

    pub fn shutdown(self) {
        self.upload_cache.clear();
        for handle in self.runners {
            handle.abort();
        }
    }
}
