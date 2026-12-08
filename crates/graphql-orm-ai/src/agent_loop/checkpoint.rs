use std::collections::BTreeSet;

use super::continuation::{AiAgentContinuation, valid_provider_reference};
use crate::{AiEgressManifest, AiError, ModelContinuation, ModelInputBlock, ModelReasoningEffort};

impl AiAgentContinuation {
    pub(crate) fn checkpoint_value(&self) -> serde_json::Value {
        // Whatever this continuation holds in memory, its stored form carries
        // entity-reference handles only.
        let mut continuation = self.continuation.clone();
        crate::entity_references::redact_model_continuation(&mut continuation);
        let mut input = self.input.clone();
        crate::entity_references::redact_model_blocks(&mut input);
        serde_json::json!({
            "formatVersion": if self.native_outcome { 4 } else { 3 },
            "continuation": continuation,
            "reasoningEffort": self.reasoning_effort,
            "input": input,
            "transfers": self.transfers,
            "replayTransfers": self.replay_transfers,
        })
    }

    pub(crate) fn from_checkpoint_value(value: serde_json::Value) -> Result<Self, AiError> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Snapshot {
            format_version: u32,
            continuation: ModelContinuation,
            #[serde(default)]
            reasoning_effort: ModelReasoningEffort,
            input: Vec<ModelInputBlock>,
            transfers: Vec<AiEgressManifest>,
            #[serde(default)]
            replay_transfers: Vec<AiEgressManifest>,
        }

        let mut snapshot: Snapshot =
            serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        // Stored history holds entity-reference handles only. Enforce that on
        // load too, so nothing a stored value carried beside a handle can be
        // replayed.
        crate::entity_references::redact_model_continuation(&mut snapshot.continuation);
        if !matches!(snapshot.format_version, 1..=4)
            || snapshot.input.is_empty()
            || snapshot.input.len() > 256
            || snapshot.input.len() != snapshot.transfers.len()
        {
            return Err(AiError::Conflict);
        }
        if snapshot.format_version == 4 {
            if snapshot.input.len() != 1
                || !snapshot.replay_transfers.is_empty()
                || !matches!(
                    snapshot.continuation,
                    ModelContinuation::ProviderResponse { .. }
                )
            {
                return Err(AiError::Conflict);
            }
            let ModelInputBlock::Json { value } = &snapshot.input[0] else {
                return Err(AiError::Conflict);
            };
            crate::provider::native_approved_outcome_hash(value).ok_or(AiError::Conflict)?;
            let transfer = &snapshot.transfers[0];
            let fingerprint = crate::orm_native_approvals::native_receipt_hash(value)?;
            if transfer.capability != crate::AiEgressCapability::ToolResult
                || !transfer.sources.iter().any(|source| {
                    source.kind == "native_approved_outcome"
                        && source.reference == fingerprint
                        && source.trust == crate::AiSourceTrust::TrustedRuntime
                })
            {
                return Err(AiError::Conflict);
            }
        } else {
            let mut call_ids = BTreeSet::new();
            for (input, transfer) in snapshot.input.iter().zip(&snapshot.transfers) {
                let ModelInputBlock::ToolResult {
                    call_id, tool_id, ..
                } = input
                else {
                    return Err(AiError::Conflict);
                };
                if !valid_provider_reference(call_id)
                    || tool_id.trim().is_empty()
                    || tool_id.len() > 1_024
                    || !call_ids.insert(call_id)
                    || transfer.capability != crate::AiEgressCapability::ToolResult
                {
                    return Err(AiError::Conflict);
                }
            }
        }
        match &snapshot.continuation {
            ModelContinuation::ProviderResponse { response_id } => {
                if !valid_provider_reference(response_id) || !snapshot.replay_transfers.is_empty() {
                    return Err(AiError::Conflict);
                }
            }
            ModelContinuation::StatelessConversation { messages, .. } => {
                let historical_results = messages
                    .iter()
                    .filter(|message| {
                        matches!(message, crate::ModelConversationMessage::Tool { .. })
                    })
                    .count();
                if !matches!(snapshot.format_version, 2 | 3)
                    || historical_results != snapshot.replay_transfers.len()
                    || snapshot.replay_transfers.iter().any(|transfer| {
                        transfer.capability != crate::AiEgressCapability::ToolResult
                    })
                    || snapshot
                        .continuation
                        .chain_reference(&snapshot.input)
                        .is_none()
                {
                    return Err(AiError::Conflict);
                }
            }
        }
        let continuation = Self {
            continuation: snapshot.continuation,
            reasoning_effort: snapshot.reasoning_effort,
            input: snapshot.input,
            transfers: snapshot.transfers,
            replay_transfers: snapshot.replay_transfers,
            native_outcome: snapshot.format_version == 4,
            native_reset_evidence: None,
            task_context: None,
        };
        if let Some(evidence) = continuation.stateless_evidence()? {
            let historical_count = evidence
                .tools
                .len()
                .checked_sub(evidence.current_tool_count)
                .ok_or(AiError::Conflict)?;
            if historical_count != continuation.replay_transfers.len()
                || evidence.current_tool_count != continuation.transfers.len()
            {
                return Err(AiError::Conflict);
            }
        }
        Ok(continuation)
    }
}
