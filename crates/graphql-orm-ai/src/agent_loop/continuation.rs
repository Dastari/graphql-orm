use std::collections::BTreeSet;

use super::task_context::AiPreparedTaskContinuationContext;
use crate::{
    AiEgressManifest, AiError, AiPersistedApplicationToolCall, ModelContinuation, ModelInputBlock,
    ModelReasoningEffort, ModelRequest,
};

/// Exact continuation material for the next provider plan.
///
/// Fields are private so call IDs and model-visible tool outputs cannot be
/// swapped after the guard matched every durable result to the preceding turn.
#[derive(Clone, Debug)]
pub struct AiAgentContinuation {
    pub(super) continuation: ModelContinuation,
    pub(super) reasoning_effort: ModelReasoningEffort,
    pub(super) input: Vec<ModelInputBlock>,
    pub(super) transfers: Vec<AiEgressManifest>,
    pub(super) replay_transfers: Vec<AiEgressManifest>,
    pub(super) native_outcome: bool,
    pub(crate) native_reset_evidence:
        Option<std::sync::Arc<crate::provider_session::AiVerifiedNativeContinuation>>,
    pub(crate) task_context: Option<std::sync::Arc<AiPreparedTaskContinuationContext>>,
}

impl AiAgentContinuation {
    /// Conservative serialized bytes of all saved continuation input plus prepared task context.
    ///
    /// This is a read-only contribution for host pricing; the complete request must additionally
    /// include provider framing, instructions, offered definitions and newly admitted images.
    ///
    /// # Errors
    /// Returns [`AiError::Conflict`] when serialization or checked size accumulation fails.
    pub fn conservative_input_bytes(&self) -> Result<u64, AiError> {
        self.input
            .iter()
            .chain(self.task_context.iter().map(|context| &context.frame))
            .try_fold(0_u64, |sum, block| {
                let bytes = serde_json::to_vec(block).map_err(|_| AiError::Conflict)?;
                sum.checked_add(u64::try_from(bytes.len()).map_err(|_| AiError::Conflict)?)
                    .ok_or(AiError::Conflict)
            })
    }

    /// Conservative byte-sized token contribution for host pricing of the saved input/context.
    ///
    /// # Errors
    /// Returns the same bounded serialization errors as [`Self::conservative_input_bytes`].
    pub fn conservative_input_tokens(&self) -> Result<u64, AiError> {
        self.conservative_input_bytes()
    }

    pub(crate) fn from_native_approved_outcome(
        continuation: ModelContinuation,
        reasoning_effort: ModelReasoningEffort,
        value: serde_json::Value,
        transfer: AiEgressManifest,
    ) -> Result<Self, AiError> {
        let candidate = Self {
            continuation,
            reasoning_effort,
            input: vec![ModelInputBlock::Json { value }],
            transfers: vec![transfer],
            replay_transfers: Vec::new(),
            native_outcome: true,
            native_reset_evidence: None,
            task_context: None,
        };
        Self::from_checkpoint_value(candidate.checkpoint_value())
    }

    pub(crate) fn from_subscription_result(
        continuation: ModelContinuation,
        reasoning_effort: ModelReasoningEffort,
        call_id: String,
        tool_id: String,
        output: serde_json::Value,
        transfer: AiEgressManifest,
        replay_transfers: Vec<AiEgressManifest>,
    ) -> Result<Self, AiError> {
        let candidate = Self {
            continuation,
            reasoning_effort,
            input: vec![ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            }],
            transfers: vec![transfer],
            replay_transfers,
            native_outcome: false,
            native_reset_evidence: None,
            task_context: None,
        };
        Self::from_checkpoint_value(candidate.checkpoint_value())
    }

    pub(crate) fn from_persisted_results(
        continuation: ModelContinuation,
        reasoning_effort: ModelReasoningEffort,
        completed_tools: &[AiPersistedApplicationToolCall],
        replay_transfers: Vec<AiEgressManifest>,
    ) -> Result<Self, AiError> {
        if completed_tools.is_empty() || completed_tools.len() > 256 {
            return Err(AiError::Conflict);
        }
        let mut input = Vec::with_capacity(completed_tools.len());
        let mut transfers = Vec::with_capacity(completed_tools.len());
        let mut call_ids = BTreeSet::new();
        for completed in completed_tools {
            if !call_ids.insert(completed.provider_call_id()) {
                return Err(AiError::Conflict);
            }
            input.push(
                completed
                    .model_input()
                    .cloned()
                    .ok_or(AiError::EgressDenied)?,
            );
            transfers.push(
                completed
                    .egress_manifest()
                    .cloned()
                    .ok_or(AiError::EgressDenied)?,
            );
        }
        let candidate = Self {
            continuation,
            reasoning_effort,
            input,
            transfers,
            replay_transfers,
            native_outcome: false,
            native_reset_evidence: None,
            task_context: None,
        };
        Self::from_checkpoint_value(candidate.checkpoint_value())
    }

    pub(crate) fn chain_reference(&self) -> Result<String, AiError> {
        self.continuation
            .chain_reference(&self.input)
            .ok_or(AiError::Conflict)
    }

    pub(crate) fn provider_response_id(&self) -> Option<&str> {
        match &self.continuation {
            ModelContinuation::ProviderResponse { response_id } => Some(response_id),
            ModelContinuation::StatelessConversation { .. } => None,
        }
    }

    pub(crate) fn input(&self) -> &[ModelInputBlock] {
        &self.input
    }

    pub(crate) fn transfers(&self) -> &[AiEgressManifest] {
        &self.transfers
    }

    pub(crate) fn replay_transfers(&self) -> &[AiEgressManifest] {
        &self.replay_transfers
    }

    pub(crate) fn apply_with_transfers(
        self,
        request: &mut ModelRequest,
    ) -> Result<Vec<AiEgressManifest>, AiError> {
        if self.task_context.is_some() {
            return Err(AiError::Conflict);
        }
        self.apply_with_bound_task_context(request)
    }

    // Only the owning capability-bound plan builder retains task-context provenance and its
    // final source guard. Other public continuation constructors cannot discard that evidence.
    pub(crate) fn apply_with_bound_task_context(
        self,
        request: &mut ModelRequest,
    ) -> Result<Vec<AiEgressManifest>, AiError> {
        if !request.input.is_empty() || request.continuation.is_some() {
            return Err(AiError::Conflict);
        }
        let expected_mode = match &self.continuation {
            ModelContinuation::ProviderResponse { .. } => {
                crate::ModelContinuationMode::ProviderRetained
            }
            ModelContinuation::StatelessConversation { .. } => {
                crate::ModelContinuationMode::StatelessReplay
            }
        };
        if request.continuation_mode != expected_mode
            || request.reasoning_effort != self.reasoning_effort
            || (expected_mode == crate::ModelContinuationMode::StatelessReplay
                && !request.instructions.is_empty())
        {
            return Err(AiError::Conflict);
        }
        request.continuation = Some(self.continuation);
        request.input = self.input;
        if let Some(context) = self.task_context {
            request.input.push(context.frame.clone());
        }
        let mut transfers = self.replay_transfers;
        transfers.extend(self.transfers);
        Ok(transfers)
    }
}

pub(super) fn valid_provider_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}
