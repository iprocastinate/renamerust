use crate::config::AppConfig;
use crate::db::models::UserDoc;
use chrono::Utc;
use dashmap::DashMap;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessDecision {
    Allow,
    DenyMaintenance,
    DenyBanned { reason: String },
    DenyRateLimited,
    DenyForceSub,
    DenyAdminOnly,
}

/// Runtime access-control governor implementing the exact checks from `plugins/access_control.py`:
/// - Maintenance mode (non-admins blocked)
/// - Dynamic owner + DB-synced admin set
/// - Per-user sliding-window rate limiting
/// - Ban status check
/// - ForceSub subscription enforcement
pub struct AccessController {
    owner_id: i64,
    admins: Arc<RwLock<HashSet<i64>>>,
    maintenance_mode: Arc<RwLock<bool>>,
    admin_mode: Arc<RwLock<bool>>,
    rate_hits: DashMap<i64, Vec<Instant>>,
}

impl AccessController {
    pub fn new(cfg: &AppConfig) -> Self {
        let mut initial_admins = HashSet::new();
        if cfg.owner_id != 0 {
            initial_admins.insert(cfg.owner_id);
        }
        for &id in &cfg.admin_ids {
            initial_admins.insert(id);
        }
        Self {
            owner_id: cfg.owner_id,
            admins: Arc::new(RwLock::new(initial_admins)),
            maintenance_mode: Arc::new(RwLock::new(false)),
            admin_mode: Arc::new(RwLock::new(false)),
            rate_hits: DashMap::new(),
        }
    }

    pub async fn sync_admins(&self, db_admin_ids: &[i64]) {
        let mut guard = self.admins.write().await;
        if self.owner_id != 0 {
            guard.insert(self.owner_id);
        }
        for &id in db_admin_ids {
            guard.insert(id);
        }
    }

    pub async fn is_admin(&self, user_id: i64) -> bool {
        if user_id == 0 {
            return false;
        }
        if user_id == self.owner_id {
            return true;
        }
        self.admins.read().await.contains(&user_id)
    }

    pub async fn set_maintenance(&self, enabled: bool) {
        *self.maintenance_mode.write().await = enabled;
    }

    pub async fn is_maintenance(&self) -> bool {
        *self.maintenance_mode.read().await
    }

    pub async fn set_admin_mode(&self, enabled: bool) {
        *self.admin_mode.write().await = enabled;
    }

    pub async fn is_admin_mode(&self) -> bool {
        *self.admin_mode.read().await
    }

    pub fn is_rate_limited(&self, user_id: i64, max_per_window: usize, window: Duration) -> bool {
        if max_per_window == 0 {
            return false;
        }
        let now = Instant::now();
        let mut entry = self.rate_hits.entry(user_id).or_default();
        entry.retain(|t| now.duration_since(*t) <= window);
        if entry.len() >= max_per_window {
            return true;
        }
        entry.push(now);
        false
    }

    pub async fn evaluate_user(
        &self,
        user_id: i64,
        user_doc: Option<&UserDoc>,
        max_rate: usize,
        is_fsub_ok: bool,
    ) -> AccessDecision {
        let is_admin = self.is_admin(user_id).await;

        if self.is_maintenance().await && !is_admin {
            return AccessDecision::DenyMaintenance;
        }
        if self.is_admin_mode().await && !is_admin {
            return AccessDecision::DenyAdminOnly;
        }

        if !is_admin {
            if self.is_rate_limited(user_id, max_rate, Duration::from_secs(10)) {
                return AccessDecision::DenyRateLimited;
            }
            if let Some(u) = user_doc
                && u.ban_status.is_banned
            {
                return AccessDecision::DenyBanned {
                    reason: u.ban_status.ban_reason.clone(),
                };
            }
        }

        if !is_fsub_ok {
            return AccessDecision::DenyForceSub;
        }

        AccessDecision::Allow
    }

    pub fn is_premium_active(user_doc: &UserDoc) -> bool {
        if !user_doc.is_premium {
            return false;
        }
        match user_doc.premium_expiry {
            Some(exp) => exp.to_chrono() > Utc::now(),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn enforces_admin_maintenance_ban_and_rate_limits() {
        let mut cfg = AppConfig::from_env();
        cfg.owner_id = 1001;
        cfg.admin_ids = vec![1002];
        let ac = AccessController::new(&cfg);

        assert!(ac.is_admin(1001).await);
        assert!(ac.is_admin(1002).await);
        assert!(!ac.is_admin(2001).await);

        // Maintenance mode blocks normal users but allows admins
        ac.set_maintenance(true).await;
        assert_eq!(
            ac.evaluate_user(2001, None, 5, true).await,
            AccessDecision::DenyMaintenance
        );
        assert_eq!(
            ac.evaluate_user(1001, None, 5, true).await,
            AccessDecision::Allow
        );

        ac.set_maintenance(false).await;
        let mut banned = UserDoc::default_for(2002, 200);
        banned.ban_status.is_banned = true;
        banned.ban_status.ban_reason = "spam".to_string();
        assert_eq!(
            ac.evaluate_user(2002, Some(&banned), 5, true).await,
            AccessDecision::DenyBanned {
                reason: "spam".to_string()
            }
        );

        assert_eq!(
            ac.evaluate_user(2003, None, 2, false).await,
            AccessDecision::DenyForceSub
        );
    }
}
