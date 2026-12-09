use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::AiProviderBackgroundSubmissionRecord;
use crate::{
    AI_EGRESS_RETENTION_PROVIDER_RESPONSE, AiBudgetReservationId, AiEgressCapability, AiError,
    AiProviderCallPlan, AiRunLease, AiRunState, AiRuntime, AiSessionAction, ModelContinuationMode,
    ModelInputBlock, ProviderKind,
};

use super::super::graph::submission_identity_from_parts;

#[derive(Clone)]
pub(super) struct PreparedBackgroundSubmission {
    pub(super) submission_id: Uuid,
    pub(super) submission_key: String,
    pub(super) provider_profile_id: String,
    pub(super) provider_model: String,
    pub(super) maximum_output_tokens: u64,
    pub(super) request_hash: String,
    pub(super) budget_reservation_id: AiBudgetReservationId,
    pub(super) egress_decision_id: Uuid,
    pub(super) egress_manifest_hash: String,
    pub(super) scope_kind: String,
    pub(super) scope_id: String,
    pub(super) tenant_id: Option<String>,
}

pub(super) fn validate_plan(lease: &AiRunLease, plan: &AiProviderCallPlan) -> Result<(), AiError> {
    let request = plan.request_ref();
    let budget = plan.budget_request();
    let manifests = plan.transfers();
    if lease.state() != AiRunState::Running
        || plan.provider_kind_ref() != &ProviderKind::OpenAi
        || budget.session_id != lease.session_id()
        || budget.run_id != lease.run_id()
        || budget.attempt_id != lease.attempt_id()
        || budget.lease_generation != lease.lease_generation()
        || request.continuation_mode != ModelContinuationMode::ProviderRetained
        || request.continuation.is_some()
        || !request.tools.is_empty()
        || !request.builtin_tools.is_empty()
        || request.maximum_output_tokens.is_none()
        || request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        || manifests.len() != 1
        || manifests[0].provider_kind != ProviderKind::OpenAi.as_str()
        || manifests[0].model != request.model
        || manifests[0].capability != AiEgressCapability::ModelInference
        || manifests[0].retention != AI_EGRESS_RETENTION_PROVIDER_RESPONSE
        || manifests[0].provider_profile_id.trim().is_empty()
        || manifests[0].provider_profile_id.len() > 200
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(super) async fn require_access(
    runtime: &AiRuntime,
    principal: &agql_auth::ResolvedPrincipal,
    lease: &AiRunLease,
    budget: &crate::AiBudgetReservationRequest,
) -> Result<(), AiError> {
    if !runtime
        .access_policy()
        .can_access_scope(principal.principal(), &budget.scope, AiSessionAction::Write)
        .await
        .is_allowed()
        || !runtime
            .access_policy()
            .can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
            .await
            .is_allowed()
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn request_hash(request: &crate::ModelRequest) -> Result<String, AiError> {
    let encoded = serde_json::to_vec(request).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(Sha256::digest(encoded)))
}

pub(super) fn submission_identity(
    lease: &AiRunLease,
    provider_profile_id: &str,
    provider_model: &str,
    request_hash: &str,
    budget_reservation_id: AiBudgetReservationId,
    egress_manifest_hash: &str,
) -> (String, Uuid) {
    submission_identity_from_parts(
        lease.run_id().0,
        lease.attempt_id(),
        lease.lease_generation(),
        provider_profile_id,
        provider_model,
        request_hash,
        budget_reservation_id.0,
        egress_manifest_hash,
    )
}

pub(super) fn submission_matches(
    submission: &AiProviderBackgroundSubmissionRecord,
    lease: &AiRunLease,
    prepared: &PreparedBackgroundSubmission,
) -> bool {
    submission.id == prepared.submission_id
        && submission.submission_key == prepared.submission_key
        && submission.session_id == lease.session_id().0
        && submission.run_id == lease.run_id().0
        && submission.attempt_id == lease.attempt_id()
        && submission.lease_generation == lease.lease_generation()
        && submission.provider_kind == "openai"
        && submission.provider_profile_id == prepared.provider_profile_id
        && submission.provider_model == prepared.provider_model
        && u64::try_from(submission.maximum_output_tokens).ok()
            == Some(prepared.maximum_output_tokens)
        && submission.request_hash == prepared.request_hash
        && submission.budget_reservation_id == prepared.budget_reservation_id.0
        && submission.egress_decision_id == prepared.egress_decision_id
        && submission.egress_manifest_hash == prepared.egress_manifest_hash
}
