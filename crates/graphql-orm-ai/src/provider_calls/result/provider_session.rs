//! Provider-session offering-reset proofs, wait-park requests, and transcript commits.

use sha2::{Digest, Sha256};

use super::AiProviderCallResult;
use crate::{AiError, AiRunLease, ModelContinuation};

impl AiProviderCallResult {
    pub(crate) fn is_withheld_native_task_context(&self) -> bool {
        self.static_offering_reset_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.task_context_only)
    }

    pub(crate) fn proves_static_offering_reset_from(&self, expected: Option<&str>) -> bool {
        self.static_offering_reset_receipt
            .as_ref()
            .is_some_and(|receipt| {
                expected == Some(receipt.original_continuation_reference.as_str())
                    && self.previous_continuation_reference.is_none()
                    && receipt.session_id == self.session_id
                    && receipt.run_id == self.run_id
                    && receipt.attempt_id == self.attempt_id
                    && receipt.lease_generation == self.lease_generation
                    && receipt.cleanup_generation > 0
                    && crate::valid_sha256(&receipt.original_cursor_fingerprint)
                    && crate::valid_sha256(&receipt.replacement_cursor_fingerprint)
                    && receipt.original_cursor_fingerprint != receipt.replacement_cursor_fingerprint
                    && crate::valid_sha256(&receipt.offering_fingerprint)
                    && self
                        .provider_session_claim
                        .as_ref()
                        .is_some_and(|claim| claim.binding_id() == receipt.replacement_binding_id)
                    && crate::valid_sha256(&receipt.outcome_hash)
            })
    }

    #[allow(dead_code)]
    pub(crate) fn provider_session_wait_park_request(
        &self,
        lease: &AiRunLease,
        wait: crate::AiProviderSessionWaitIdentity,
        source_checkpoint_id: uuid::Uuid,
        source_checkpoint_fingerprint: impl Into<String>,
    ) -> Result<crate::AiProviderSessionWaitParkRequest, AiError> {
        let source_checkpoint_fingerprint = source_checkpoint_fingerprint.into();
        let claim = self
            .provider_session_claim
            .as_ref()
            .filter(|claim| {
                self.session_id == lease.session_id()
                    && self.run_id == lease.run_id()
                    && self.attempt_id == lease.attempt_id()
                    && self.lease_generation == lease.lease_generation()
                    && claim.session_id() == lease.session_id()
                    && claim.run_id() == lease.run_id()
                    && claim.attempt_id() == lease.attempt_id()
                    && claim.run_lease_generation() == lease.lease_generation()
            })
            .ok_or(AiError::Conflict)?;
        if source_checkpoint_id.is_nil()
            || !crate::valid_sha256(&source_checkpoint_fingerprint)
            || self.uses_stateless_continuation()
            || self.tool_calls.is_empty()
            || !self.interactive_tool_results.is_empty()
            || !self.native_control_receipts.is_empty()
        {
            return Err(AiError::Conflict);
        }
        let continuation = self.next_continuation()?;
        if !matches!(continuation, ModelContinuation::ProviderResponse { .. }) {
            return Err(AiError::Conflict);
        }
        let provider_result =
            serde_json::to_vec(&self.checkpoint_value()).map_err(|_| AiError::PersistenceFailed)?;
        let continuation =
            serde_json::to_vec(&continuation).map_err(|_| AiError::PersistenceFailed)?;
        let mut digest = Sha256::new();
        digest.update(b"graphql-orm-ai/provider-session-wait-continuation/v1\0");
        digest.update(source_checkpoint_id.as_bytes());
        digest.update(source_checkpoint_fingerprint.as_bytes());
        digest.update(claim.binding_id().as_bytes());
        digest.update(claim.binding_claim_generation().to_be_bytes());
        digest.update((provider_result.len() as u64).to_be_bytes());
        digest.update(provider_result);
        digest.update((continuation.len() as u64).to_be_bytes());
        digest.update(continuation);
        crate::AiProviderSessionWaitParkRequest::new(
            claim.clone(),
            wait,
            source_checkpoint_id,
            source_checkpoint_fingerprint,
            hex::encode(digest.finalize()),
        )
    }

    pub(crate) fn native_provider_session_wait_park_request(
        &self,
        lease: &AiRunLease,
        wait: crate::AiProviderSessionWaitIdentity,
        source_checkpoint_id: uuid::Uuid,
        source_checkpoint_fingerprint: impl Into<String>,
    ) -> Result<crate::AiProviderSessionWaitParkRequest, AiError> {
        if self
            .native_control_receipts
            .iter()
            .filter(|receipt| receipt.kind() == crate::AiNativeToolControlKind::ApprovalPending)
            .count()
            != 1
            || !self.completes_interactive_tool_calls()
        {
            return Err(AiError::Conflict);
        }
        let mut pending = self.clone();
        // The ordinary helper still checks exact retained claim/source/continuation.
        // Bind the complete ordered receipt transcript into the native source hash.
        pending.interactive_tool_results.clear();
        pending.native_control_receipts.clear();
        pending.provider_session_wait_park_request(
            lease,
            wait,
            source_checkpoint_id,
            source_checkpoint_fingerprint,
        )
    }

    pub(crate) fn provider_session_commit(
        &self,
        assistant_message_id: uuid::Uuid,
    ) -> Result<Option<crate::AiProviderSessionCommit>, AiError> {
        let Some(claim) = &self.provider_session_claim else {
            return Ok(None);
        };
        let through_message_sequence = claim
            .through_message_sequence()
            .checked_add(2)
            .ok_or(AiError::PersistenceFailed)?;
        let request =
            serde_json::to_vec(&self.request_snapshot).map_err(|_| AiError::PersistenceFailed)?;
        let events = serde_json::to_vec(&self.events).map_err(|_| AiError::PersistenceFailed)?;
        let tool_results = self.native_outcome_checkpoint_values()?;
        let tool_results =
            serde_json::to_vec(&tool_results).map_err(|_| AiError::PersistenceFailed)?;
        let mut digest = Sha256::new();
        digest.update(b"graphql-orm-ai/provider-session-transcript/v1\0");
        digest.update(claim.transcript_fingerprint().as_bytes());
        digest.update(self.session_id.0.as_bytes());
        digest.update(self.run_id.0.as_bytes());
        digest.update(assistant_message_id.as_bytes());
        digest.update(through_message_sequence.to_be_bytes());
        for value in [&request, &events, &tool_results] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
        crate::AiProviderSessionCommit::new(
            assistant_message_id,
            through_message_sequence,
            hex::encode(digest.finalize()),
        )
        .map(Some)
    }
}
