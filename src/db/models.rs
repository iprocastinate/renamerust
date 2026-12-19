use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BanStatus {
    #[serde(default)]
    pub is_banned: bool,
    #[serde(default)]
    pub ban_duration: i64,
    #[serde(default)]
    pub ban_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserDoc {
    #[serde(rename = "_id")]
    pub id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub is_premium: bool,
    #[serde(default)]
    pub premium_expiry: Option<bson::DateTime>,
    #[serde(default)]
    pub token: i64,
    #[serde(default)]
    pub has_free_trial: bool,
    #[serde(default = "default_media_type")]
    pub media_type: String,
    #[serde(default)]
    pub anilist_thumb: bool,
    #[serde(default = "default_off")]
    pub thumb_engine: String,
    #[serde(default)]
    pub audio_conv_enabled: bool,
    #[serde(default = "default_audio_format")]
    pub audio_format: String,
    #[serde(default = "default_audio_bitrate")]
    pub audio_bitrate: String,
    #[serde(default)]
    pub ban_status: BanStatus,
    #[serde(default)]
    pub meta_revision: i64,
    #[serde(default)]
    pub metadata_history: Vec<bson::Bson>,
    #[serde(default)]
    pub metadata_profiles: HashMap<String, bson::Bson>,
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub thumb_b64: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub format_template: Option<String>,
    #[serde(default = "default_rename_mode")]
    pub rename_mode: String,
    #[serde(default)]
    pub rename_source: Option<String>,
    #[serde(default)]
    pub verify_expiry: Option<bson::DateTime>,
}

fn default_media_type() -> String {
    "document".to_string()
}
fn default_off() -> String {
    "off".to_string()
}
fn default_audio_format() -> String {
    "aac".to_string()
}
fn default_audio_bitrate() -> String {
    "128k".to_string()
}
fn default_rename_mode() -> String {
    "auto".to_string()
}

impl UserDoc {
    pub fn default_for(user_id: i64, default_token: i64) -> Self {
        Self {
            id: user_id,
            username: String::new(),
            first_name: String::new(),
            is_premium: false,
            premium_expiry: None,
            token: default_token,
            has_free_trial: false,
            media_type: default_media_type(),
            anilist_thumb: false,
            thumb_engine: default_off(),
            audio_conv_enabled: false,
            audio_format: default_audio_format(),
            audio_bitrate: default_audio_bitrate(),
            ban_status: BanStatus::default(),
            meta_revision: 0,
            metadata_history: Vec::new(),
            metadata_profiles: HashMap::new(),
            file_id: None,
            thumb_b64: None,
            caption: None,
            format_template: None,
            rename_mode: default_rename_mode(),
            rename_source: None,
            verify_expiry: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Downloading,
    Processing,
    Uploading,
    Recovering,
    Done,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Processing => "processing",
            Self::Uploading => "uploading",
            Self::Recovering => "recovering",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    pub fn can_transition_to(&self, next: JobStatus) -> bool {
        match self {
            Self::Queued => matches!(
                next,
                Self::Downloading | Self::Cancelled | Self::Failed | Self::Recovering
            ),
            Self::Downloading => matches!(
                next,
                Self::Downloading
                    | Self::Processing
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recovering
            ),
            Self::Processing => matches!(
                next,
                Self::Processing
                    | Self::Uploading
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recovering
            ),
            Self::Uploading => matches!(
                next,
                Self::Uploading | Self::Done | Self::Cancelled | Self::Failed | Self::Recovering
            ),
            Self::Recovering => matches!(next, Self::Queued | Self::Cancelled | Self::Failed),
            Self::Done => false,
            Self::Failed | Self::Cancelled => matches!(next, Self::Queued),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenChargeState {
    NotCharged,
    ChargePending,
    Charged,
    RefundPending,
    Refunded,
}

impl TokenChargeState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotCharged => "not_charged",
            Self::ChargePending => "charge_pending",
            Self::Charged => "charged",
            Self::RefundPending => "refund_pending",
            Self::Refunded => "refunded",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobDoc {
    pub job_id: String,
    pub user_id: i64,
    pub chat_id: i64,
    pub file_id: String,
    pub file_name: String,
    pub message_id: Option<i64>,
    pub status: JobStatus,
    pub attempt_id: i64,
    pub attempt_number: i64,
    pub execution_retry_count: i64,
    pub recovery_count: i64,
    pub retry_count: i64,
    pub dispatch_epoch: String,
    pub dispatch_generation: i64,
    pub token_charge_state: TokenChargeState,
    pub token_charged: bool,
    pub lease_owner: Option<String>,
    pub lease_token: Option<String>,
    pub lease_until: Option<bson::DateTime>,
    pub error: Option<String>,
    pub status_msg_id: Option<i64>,
    pub created_at: bson::DateTime,
    pub updated_at: bson::DateTime,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_status_transitions_match_python_ledger() {
        assert!(JobStatus::Queued.can_transition_to(JobStatus::Downloading));
        assert!(JobStatus::Downloading.can_transition_to(JobStatus::Processing));
        assert!(JobStatus::Processing.can_transition_to(JobStatus::Uploading));
        assert!(JobStatus::Uploading.can_transition_to(JobStatus::Done));
        assert!(!JobStatus::Done.can_transition_to(JobStatus::Queued));
        assert!(JobStatus::Failed.can_transition_to(JobStatus::Queued));
        assert!(JobStatus::Cancelled.can_transition_to(JobStatus::Queued));
    }

    #[test]
    fn user_doc_bson_roundtrip_preserves_schema_keys() {
        let user = UserDoc::default_for(42, 200);
        let doc = bson::to_document(&user).expect("serialize to bson");
        assert_eq!(doc.get_i64("_id").unwrap(), 42);
        assert_eq!(doc.get_i64("token").unwrap(), 200);
        assert_eq!(doc.get_str("media_type").unwrap(), "document");
        assert!(!doc.get_bool("is_premium").unwrap());
    }
}
