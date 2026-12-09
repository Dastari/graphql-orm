//! Internal native approval preparation records, limits, and hashing.

use crate::orm_runs::PreparedToolLifecycleEvent;
use crate::{AiEgressManifest, AiToolCallId};

/// Protected preparation supplied only after current authorization and preview.
pub(crate) struct PreparedNativeApprovalCandidate {
    pub binding_hash: String,
    pub preview_hash: String,
    pub protected_preparation: serde_json::Value,
    pub prepared_event: PreparedToolLifecycleEvent,
}

// A bounded preview can grow when protected envelopes encode ciphertext. This
// custody ceiling is separate from the 2 MiB plaintext preview-details limit.
pub(super) const MAXIMUM_PROTECTED_NATIVE_PREPARATION_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct PreparedNativeApprovalReceipt {
    pub protected_receipt: serde_json::Value,
    pub receipt_hash: String,
    pub egress_decision_id: uuid::Uuid,
    pub egress_manifest_hash: String,
}

pub(crate) struct PreparedNativeBlockedReceipt {
    pub candidate_id: AiToolCallId,
    pub receipt: PreparedNativeApprovalReceipt,
    pub disclosure_schema_fingerprint: String,
    pub event: PreparedToolLifecycleEvent,
}

impl PreparedNativeApprovalCandidate {
    pub(crate) fn valid(&self) -> bool {
        [&self.binding_hash, &self.preview_hash]
            .into_iter()
            .all(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            && self.protected_preparation.is_object()
            && serde_json::to_vec(&self.protected_preparation)
                .is_ok_and(|bytes| bytes.len() <= MAXIMUM_PROTECTED_NATIVE_PREPARATION_BYTES)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredNativeControlReceipt {
    pub(crate) format_version: u8,
    pub(crate) provider_call_id: String,
    pub(crate) tool_id: String,
    pub(crate) egress_manifest: AiEgressManifest,
    pub(crate) egress_decision_id: uuid::Uuid,
}

pub(crate) fn native_receipt_hash(value: &serde_json::Value) -> Result<String, crate::AiError> {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).map_err(|_| crate::AiError::PersistenceFailed)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}
