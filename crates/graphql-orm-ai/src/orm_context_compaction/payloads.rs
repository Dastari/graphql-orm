use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::types::AiContextSourceMessage;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CompactionPrompt {
    pub(super) format_version: u32,
    pub(super) session_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) parent: Option<PromptParent>,
    pub(super) messages: Vec<PromptMessage>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptParent {
    pub(super) checkpoint_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
    pub(super) summary: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptMessage {
    pub(super) message_id: Uuid,
    pub(super) sequence: i64,
    pub(super) role: String,
    pub(super) blocks: Vec<PromptBlock>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PromptBlock {
    pub(super) block_id: Uuid,
    pub(super) kind: String,
    pub(super) content: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StoredCheckpointPayload {
    pub(super) format_version: u32,
    pub(super) checkpoint_id: Uuid,
    pub(super) session_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
    pub(super) summary: String,
    pub(super) parent: Option<StoredParent>,
    pub(super) source_messages: Vec<AiContextSourceMessage>,
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) budget_reservation_id: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StoredParent {
    pub(super) checkpoint_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
}
