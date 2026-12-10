//! Deterministic terminal identities and submission/budget binding checks.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::AiError;
use crate::persistence::{AiBudgetReservationRecord, AiProviderBackgroundSubmissionRecord};

use super::super::types::AiOpenAiBackgroundReconciliationClaim;

pub(in crate::orm_background) fn background_terminal_identity(
    submission_id: Uuid,
    purpose: &str,
) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/background-terminal/v1\0");
    hasher.update(submission_id.as_bytes());
    hasher.update([0]);
    hasher.update(purpose.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(id)
}

pub(in crate::orm_background) fn validate_observation_submission_binding(
    submission: &AiProviderBackgroundSubmissionRecord,
    claim: &AiOpenAiBackgroundReconciliationClaim,
) -> Result<(), AiError> {
    if submission.id != claim.submission_id
        || submission.submission_key != claim.submission_key
        || submission.session_id != claim.session_id.0
        || submission.run_id != claim.run_id.0
        || submission.attempt_id != claim.attempt_id
        || submission.lease_generation != claim.original_lease_generation
        || submission.provider_kind != "openai"
        || submission.provider_profile_id != claim.provider_profile_id
        || submission.provider_model != claim.provider_model
        || u64::try_from(submission.maximum_output_tokens).ok() != Some(claim.maximum_output_tokens)
        || submission.provider_store != Some(claim.provider_store)
        || submission.provider_response_id.as_deref() != Some(claim.provider_response_id.as_str())
        || submission.provider_created_at != Some(claim.provider_created_at)
        || submission.request_hash != claim.request_hash
        || submission.budget_reservation_id != claim.budget_reservation_id.0
        || submission.egress_decision_id != claim.original_egress_decision_id
        || submission.egress_manifest_hash != claim.original_egress_manifest_hash
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(in crate::orm_background) fn validate_terminal_budget_binding(
    budget: &AiBudgetReservationRecord,
    claim: &AiOpenAiBackgroundReconciliationClaim,
) -> Result<(), AiError> {
    if budget.id != claim.budget_reservation_id.0
        || budget.session_id != claim.session_id.0
        || budget.run_id != claim.run_id.0
        || budget.attempt_id != claim.attempt_id
        || budget.lease_generation != claim.original_lease_generation
        || budget.provider_kind != "openai"
        || budget.provider_model != claim.provider_model
        || budget.pricing_policy_version.trim().is_empty()
        || budget.pricing_policy_version.len() > 256
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}
