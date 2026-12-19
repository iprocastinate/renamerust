pub mod cache;
pub mod models;

use anyhow::{Context, Result};
use bson::{DateTime as BsonDateTime, Document, doc};
use chrono::Utc;
use mongodb::{
    Client, Collection, Database as MongoDb, IndexModel,
    options::{ClientOptions, IndexOptions, UpdateOptions},
};
use std::time::Duration;
use tracing::{info, warn};

use crate::db::cache::FastCache;
use crate::db::models::{JobDoc, JobStatus, TokenChargeState, UserDoc};

pub const COL_USERS: &str = "user";
pub const COL_RENAME_LOGS: &str = "rename_logs";
pub const COL_TOKEN_LINKS: &str = "token_links";
pub const COL_GLOBAL_SETTINGS: &str = "global_settings";
pub const COL_AUTO_DELETE_QUEUE: &str = "auto_delete_queue";
pub const COL_BROADCAST_CHECKPOINTS: &str = "broadcast_checkpoints";
pub const COL_BROADCAST_LEDGER: &str = "broadcast_ledger";
pub const COL_TOKEN_TXS: &str = "token_txs";
pub const COL_ADMINS: &str = "admins";
pub const COL_JOBS: &str = "jobs";
pub const COL_FSUB: &str = "fsub";
pub const COL_FSUB_SETTINGS: &str = "settings";
pub const COL_FSUB_RQST_GLOBAL: &str = "request_forcesub";
pub const COL_FSUB_RQST_CHANNEL: &str = "request_forcesub_channel";
pub const COL_FSUB_CHANNELS: &str = "channels";

/// Unified async MongoDB repository preserving all 15 AutoRename collections & indexes.
#[derive(Clone)]
pub struct Database {
    client: Client,
    db: MongoDb,
    default_token: i64,
    user_cache: std::sync::Arc<FastCache<i64, UserDoc>>,
    user_exists_cache: std::sync::Arc<FastCache<i64, bool>>,
    admin_cache: std::sync::Arc<FastCache<String, Vec<i64>>>,
    settings_cache: std::sync::Arc<FastCache<String, bson::Bson>>,
}

impl Database {
    pub async fn connect(uri: &str, db_name: &str, default_token: i64) -> Result<Self> {
        let mut opts = ClientOptions::parse(uri)
            .await
            .context("Failed to parse MongoDB connection URI")?;
        opts.max_pool_size = Some(32);
        opts.min_pool_size = Some(0);
        opts.max_idle_time = Some(Duration::from_secs(60));
        opts.connect_timeout = Some(Duration::from_secs(30));
        opts.server_selection_timeout = Some(Duration::from_secs(30));

        let client = Client::with_options(opts).context("Failed to construct MongoDB client")?;
        let db = client.database(db_name);

        let repo = Self {
            client,
            db,
            default_token,
            user_cache: std::sync::Arc::new(FastCache::new(10_000, Duration::from_secs(60))),
            user_exists_cache: std::sync::Arc::new(FastCache::new(10_000, Duration::from_secs(60))),
            admin_cache: std::sync::Arc::new(FastCache::new(100, Duration::from_secs(300))),
            settings_cache: std::sync::Arc::new(FastCache::new(500, Duration::from_secs(30))),
        };

        repo.ping().await?;
        info!(database = db_name, "MongoDB Atlas connection established");
        Ok(repo)
    }

    pub fn collection<T: Send + Sync>(&self, name: &str) -> Collection<T> {
        self.db.collection::<T>(name)
    }

    pub async fn ping(&self) -> Result<()> {
        self.db
            .run_command(doc! { "ping": 1 })
            .await
            .context("MongoDB ping failed")?;
        Ok(())
    }

    /// Idempotently creates the exact performance & TTL indexes defined in helper/database.py & job_ledger.py.
    pub async fn ensure_indexes(&self) -> Result<()> {
        let users = self.collection::<Document>(COL_USERS);
        let user_indexes = vec![
            idx(doc! { "username": 1 }, "username_1", false, false, None),
            idx(
                doc! { "ban_status.is_banned": 1, "_id": 1 },
                "ban_status_id",
                false,
                false,
                None,
            ),
            idx(
                doc! { "is_premium": 1, "premium_expiry": 1 },
                "is_premium_1_premium_expiry_1",
                false,
                false,
                None,
            ),
            idx(
                doc! { "referral_code": 1 },
                "referral_code_sparse",
                false,
                true,
                None,
            ),
            idx(
                doc! { "last_active": -1 },
                "last_active_-1",
                false,
                true,
                None,
            ),
            idx(doc! { "media_type": 1 }, "media_type_1", false, true, None),
        ];
        ensure_collection_indexes(&users, user_indexes, COL_USERS).await;

        let rename_logs = self.collection::<Document>(COL_RENAME_LOGS);
        ensure_collection_indexes(
            &rename_logs,
            vec![
                idx(doc! { "user_id": 1 }, "user_id_1", false, false, None),
                idx(
                    doc! { "last_rename": -1 },
                    "last_rename_-1",
                    false,
                    true,
                    None,
                ),
                idx(
                    doc! { "rename_count": -1, "_id": 1 },
                    "rename_count_top",
                    false,
                    true,
                    None,
                ),
                idx(
                    doc! { "rename_count": -1 },
                    "rename_count_-1",
                    false,
                    true,
                    None,
                ),
            ],
            COL_RENAME_LOGS,
        )
        .await;

        let token_links = self.collection::<Document>(COL_TOKEN_LINKS);
        ensure_collection_indexes(
            &token_links,
            vec![
                idx(doc! { "user_id": 1 }, "user_id_1", false, false, None),
                idx(doc! { "used": 1 }, "used_1", false, false, None),
                idx(
                    doc! { "expiry": 1 },
                    "expiry_1",
                    false,
                    false,
                    Some(Duration::from_secs(172_800)),
                ),
            ],
            COL_TOKEN_LINKS,
        )
        .await;

        let auto_del = self.collection::<Document>(COL_AUTO_DELETE_QUEUE);
        ensure_collection_indexes(
            &auto_del,
            vec![
                idx(
                    doc! { "delete_at": 1, "locked_until": 1, "attempts": 1 },
                    "delete_due_lock_attempts",
                    false,
                    false,
                    None,
                ),
                idx(
                    doc! { "claim_token": 1 },
                    "claim_token_sparse",
                    false,
                    true,
                    None,
                ),
            ],
            COL_AUTO_DELETE_QUEUE,
        )
        .await;

        let token_txs = self.collection::<Document>(COL_TOKEN_TXS);
        ensure_collection_indexes(
            &token_txs,
            vec![idx(
                doc! { "created_at": 1 },
                "token_tx_ttl",
                false,
                false,
                Some(Duration::from_secs(604_800)),
            )],
            COL_TOKEN_TXS,
        )
        .await;

        let jobs = self.collection::<Document>(COL_JOBS);
        ensure_collection_indexes(
            &jobs,
            vec![
                idx(doc! { "job_id": 1 }, "job_id_unique", true, false, None),
                idx(
                    doc! { "status": 1, "updated_at": 1 },
                    "status_updated",
                    false,
                    false,
                    None,
                ),
                idx(
                    doc! { "status": 1, "lease_until": 1 },
                    "status_lease",
                    false,
                    false,
                    None,
                ),
                idx(
                    doc! { "user_id": 1, "status": 1 },
                    "user_status",
                    false,
                    false,
                    None,
                ),
                idx(
                    doc! { "user_id": 1, "updated_at": -1 },
                    "user_updated",
                    false,
                    false,
                    None,
                ),
                idx(
                    doc! { "token_charge_state": 1 },
                    "token_charge_state_1",
                    false,
                    false,
                    None,
                ),
            ],
            COL_JOBS,
        )
        .await;

        let broadcast_ledger = self.collection::<Document>(COL_BROADCAST_LEDGER);
        ensure_collection_indexes(
            &broadcast_ledger,
            vec![idx(
                doc! { "b_id": 1, "uid": 1 },
                "broadcast_uid_unique",
                true,
                false,
                None,
            )],
            COL_BROADCAST_LEDGER,
        )
        .await;

        let broadcast_cp = self.collection::<Document>(COL_BROADCAST_CHECKPOINTS);
        ensure_collection_indexes(
            &broadcast_cp,
            vec![idx(
                doc! { "status": 1, "saved_at": -1 },
                "checkpoint_status",
                false,
                false,
                None,
            )],
            COL_BROADCAST_CHECKPOINTS,
        )
        .await;

        Ok(())
    }

    pub async fn ensure_user(
        &self,
        user_id: i64,
        username: &str,
        first_name: &str,
    ) -> Result<UserDoc> {
        if let Some(u) = self.user_cache.get(&user_id) {
            return Ok(u);
        }

        let col = self.collection::<Document>(COL_USERS);
        let default_doc = UserDoc::default_for(user_id, self.default_token);
        let mut default_bson = bson::to_document(&default_doc)?;
        default_bson.remove("_id");
        default_bson.remove("username");
        default_bson.remove("first_name");

        let update = doc! {
            "$set": {
                "username": username,
                "first_name": first_name,
            },
            "$setOnInsert": default_bson,
        };
        let opts = UpdateOptions::builder().upsert(true).build();
        col.update_one(doc! { "_id": user_id }, update)
            .with_options(opts)
            .await?;

        self.user_exists_cache.set(user_id, true, None);
        let typed_col = self.collection::<UserDoc>(COL_USERS);
        let found = typed_col
            .find_one(doc! { "_id": user_id })
            .await?
            .unwrap_or(default_doc);
        self.user_cache.set(user_id, found.clone(), None);
        Ok(found)
    }

    pub async fn get_admin_ids(&self) -> Result<Vec<i64>> {
        let key = "admins".to_string();
        if let Some(cached) = self.admin_cache.get(&key) {
            return Ok(cached);
        }
        let col = self.collection::<Document>(COL_ADMINS);
        let mut cursor = col.find(doc! {}).await?;
        let mut ids = Vec::new();
        while cursor.advance().await? {
            if let Ok(doc) = cursor.deserialize_current()
                && let Ok(id) = doc.get_i64("_id")
            {
                ids.push(id);
            }
        }
        self.admin_cache.set(key, ids.clone(), None);
        Ok(ids)
    }

    pub async fn get_variable(&self, key: &str, default_val: &str) -> Result<String> {
        if let Some(bson::Bson::String(s)) = self.settings_cache.get(&key.to_string()) {
            return Ok(s);
        }
        let col = self.collection::<Document>(COL_GLOBAL_SETTINGS);
        if let Some(doc) = col.find_one(doc! { "_id": key }).await?
            && let Ok(val) = doc.get_str("value")
        {
            self.settings_cache
                .set(key.to_string(), bson::Bson::String(val.to_string()), None);
            return Ok(val.to_string());
        }
        Ok(default_val.to_string())
    }

    pub async fn set_variable(&self, key: &str, val: &str) -> Result<()> {
        let col = self.collection::<Document>(COL_GLOBAL_SETTINGS);
        let opts = UpdateOptions::builder().upsert(true).build();
        col.update_one(doc! { "_id": key }, doc! { "$set": { "value": val } })
            .with_options(opts)
            .await?;
        self.settings_cache
            .set(key.to_string(), bson::Bson::String(val.to_string()), None);
        Ok(())
    }

    pub async fn create_job(
        &self,
        user_id: i64,
        chat_id: i64,
        file_id: &str,
        file_name: &str,
        message_id: Option<i64>,
    ) -> Result<String> {
        let job_id = format!("{user_id}:{file_id}");
        let now = BsonDateTime::from_chrono(Utc::now());
        let doc = JobDoc {
            job_id: job_id.clone(),
            user_id,
            chat_id,
            file_id: file_id.to_string(),
            file_name: file_name.to_string(),
            message_id,
            status: JobStatus::Queued,
            attempt_id: 0,
            attempt_number: 0,
            execution_retry_count: 0,
            recovery_count: 0,
            retry_count: 0,
            dispatch_epoch: uuid::Uuid::new_v4().simple().to_string(),
            dispatch_generation: 0,
            token_charge_state: TokenChargeState::NotCharged,
            token_charged: false,
            lease_owner: None,
            lease_token: None,
            lease_until: None,
            error: None,
            status_msg_id: None,
            created_at: now,
            updated_at: now,
        };
        let col = self.collection::<JobDoc>(COL_JOBS);
        col.insert_one(doc).await?;
        Ok(job_id)
    }

    pub async fn transition_job(
        &self,
        job_id: &str,
        status: JobStatus,
        error: Option<&str>,
    ) {
        let col = self.collection::<Document>(COL_JOBS);
        let status_str = bson::to_bson(&status)
            .ok()
            .and_then(|b| b.as_str().map(ToString::to_string))
            .unwrap_or_else(|| "unknown".to_string());
        let mut set_doc = doc! {
            "status": status_str,
            "updated_at": BsonDateTime::from_chrono(Utc::now()),
        };
        if let Some(err) = error {
            set_doc.insert("error", err);
        }
        let _ = col
            .update_one(doc! { "job_id": job_id }, doc! { "$set": set_doc })
            .await;
    }

    pub async fn fsub_channels(&self) -> Result<Vec<i64>> {
        let col = self.collection::<Document>(COL_FSUB);
        let mut cursor = col.find(doc! {}).await?;
        let mut out = Vec::new();
        while cursor.advance().await? {
            if let Ok(doc) = cursor.deserialize_current()
                && let Ok(cid) = doc.get_i64("_id")
            {
                out.push(cid);
            }
        }
        Ok(out)
    }

    pub async fn add_fsub_channel(&self, channel_id: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_FSUB);
        let opts = UpdateOptions::builder().upsert(true).build();
        col.update_one(
            doc! { "_id": channel_id },
            doc! { "$setOnInsert": { "_id": channel_id, "mode": "off", "created_at": Utc::now().timestamp() } },
        )
        .with_options(opts)
        .await?;
        Ok(())
    }

    pub async fn remove_fsub_channel(&self, channel_id: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_FSUB);
        col.delete_one(doc! { "_id": channel_id }).await?;
        let rqst = self.collection::<Document>(COL_FSUB_RQST_CHANNEL);
        let _ = rqst.delete_many(doc! { "channel_id": channel_id }).await;
        Ok(())
    }

    pub async fn add_admin(&self, user_id: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_ADMINS);
        let opts = UpdateOptions::builder().upsert(true).build();
        col.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "_id": user_id, "added_at": BsonDateTime::from_chrono(Utc::now()) } },
        )
        .with_options(opts)
        .await?;
        self.admin_cache.pop(&"admins".to_string());
        Ok(())
    }

    pub async fn remove_admin(&self, user_id: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_ADMINS);
        col.delete_one(doc! { "_id": user_id }).await?;
        self.admin_cache.pop(&"admins".to_string());
        Ok(())
    }

    pub async fn ban_user(&self, user_id: i64, reason: &str, duration_sec: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_USERS);
        let opts = UpdateOptions::builder().upsert(true).build();
        col.update_one(
            doc! { "_id": user_id },
            doc! { "$set": {
                "ban_status.is_banned": true,
                "ban_status.ban_duration": duration_sec,
                "ban_status.ban_reason": reason
            } },
        )
        .with_options(opts)
        .await?;
        self.user_cache.pop(&user_id);
        Ok(())
    }

    pub async fn unban_user(&self, user_id: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_USERS);
        col.update_one(
            doc! { "_id": user_id },
            doc! { "$set": {
                "ban_status.is_banned": false,
                "ban_status.ban_duration": 0_i64,
                "ban_status.ban_reason": ""
            } },
        )
        .await?;
        self.user_cache.pop(&user_id);
        Ok(())
    }

    pub async fn list_banned_users(&self, limit: i64) -> Result<Vec<(i64, String)>> {
        let col = self.collection::<Document>(COL_USERS);
        let mut cursor = col.find(doc! { "ban_status.is_banned": true }).await?;
        let mut out = Vec::new();
        while cursor.advance().await? && (out.len() as i64) < limit {
            if let Ok(d) = cursor.deserialize_current()
                && let Ok(uid) = d.get_i64("_id")
            {
                let reason = d
                    .get_document("ban_status")
                    .ok()
                    .and_then(|bs| bs.get_str("ban_reason").ok())
                    .unwrap_or("")
                    .to_string();
                out.push((uid, reason));
            }
        }
        Ok(out)
    }

    pub async fn set_premium(&self, user_id: i64, expiry: Option<BsonDateTime>) -> Result<()> {
        let col = self.collection::<Document>(COL_USERS);
        let opts = UpdateOptions::builder().upsert(true).build();
        let exp_bson = expiry.map(bson::Bson::DateTime).unwrap_or(bson::Bson::Null);
        col.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "is_premium": true, "premium_expiry": exp_bson } },
        )
        .with_options(opts)
        .await?;
        self.user_cache.pop(&user_id);
        Ok(())
    }

    pub async fn remove_premium(&self, user_id: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_USERS);
        col.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "is_premium": false, "premium_expiry": bson::Bson::Null } },
        )
        .await?;
        self.user_cache.pop(&user_id);
        Ok(())
    }

    pub async fn list_premium_users(&self, limit: i64) -> Result<Vec<i64>> {
        let col = self.collection::<Document>(COL_USERS);
        let mut cursor = col.find(doc! { "is_premium": true }).await?;
        let mut out = Vec::new();
        while cursor.advance().await? && (out.len() as i64) < limit {
            if let Ok(d) = cursor.deserialize_current()
                && let Ok(uid) = d.get_i64("_id")
            {
                out.push(uid);
            }
        }
        Ok(out)
    }

    pub async fn adjust_tokens(&self, user_id: i64, delta: i64) -> Result<i64> {
        let col = self.collection::<Document>(COL_USERS);
        let _ = self.ensure_user(user_id, "", "").await;
        col.update_one(doc! { "_id": user_id }, doc! { "$inc": { "token": delta } })
            .await?;
        self.user_cache.pop(&user_id);
        let updated = col.find_one(doc! { "_id": user_id }).await?;
        Ok(updated.and_then(|d| d.get_i64("token").ok()).unwrap_or(0))
    }

    pub async fn set_tokens(&self, user_id: i64, amount: i64) -> Result<()> {
        let col = self.collection::<Document>(COL_USERS);
        let _ = self.ensure_user(user_id, "", "").await;
        col.update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "token": amount.max(0) } },
        )
        .await?;
        self.user_cache.pop(&user_id);
        Ok(())
    }

    pub async fn set_user_field(&self, user_id: i64, field: &str, value: bson::Bson) -> Result<()> {
        let col = self.collection::<Document>(COL_USERS);
        let _ = self.ensure_user(user_id, "", "").await;
        col.update_one(doc! { "_id": user_id }, doc! { "$set": { field: value } })
            .await?;
        self.user_cache.pop(&user_id);
        Ok(())
    }

    pub async fn top_renamers(&self, limit: usize) -> Result<Vec<(i64, i64)>> {
        self.top_renamers_since(None, limit).await
    }

    pub async fn top_renamers_since(
        &self,
        since: Option<bson::DateTime>,
        limit: usize,
    ) -> Result<Vec<(i64, i64)>> {
        let col = self.collection::<Document>(COL_RENAME_LOGS);
        let filter = match since {
            Some(dt) => doc! { "rename_count": { "$gt": 0 }, "last_rename": { "$gte": dt } },
            None => doc! { "rename_count": { "$gt": 0 } },
        };
        let mut cursor = col
            .find(filter)
            .sort(doc! { "rename_count": -1 })
            .await?;
        let mut out = Vec::new();
        while cursor.advance().await? && out.len() < limit {
            if let Ok(d) = cursor.deserialize_current() {
                let uid = d
                    .get("user_id")
                    .or_else(|| d.get("_id"))
                    .and_then(|b| b.as_i64().or_else(|| b.as_i32().map(i64::from)))
                    .unwrap_or(0);
                let cnt = d
                    .get("rename_count")
                    .and_then(|b| b.as_i64().or_else(|| b.as_i32().map(i64::from)))
                    .unwrap_or(0);
                if uid != 0 && cnt > 0 {
                    out.push((uid, cnt));
                }
            }
        }
        Ok(out)
    }

    pub fn inner_client(&self) -> &Client {
        &self.client
    }
}

fn idx(
    keys: Document,
    name: &str,
    unique: bool,
    sparse: bool,
    expire_after: Option<Duration>,
) -> IndexModel {
    let opts = IndexOptions::builder()
        .name(Some(name.to_string()))
        .unique(Some(unique))
        .sparse(Some(sparse))
        .expire_after(expire_after)
        .build();
    IndexModel::builder().keys(keys).options(Some(opts)).build()
}

async fn ensure_collection_indexes(
    col: &Collection<Document>,
    desired: Vec<IndexModel>,
    col_name: &str,
) {
    if let Err(err) = col.create_indexes(desired).await {
        warn!(collection = col_name, error = %err, "Failed to verify/create MongoDB indexes cleanly");
    }
}
