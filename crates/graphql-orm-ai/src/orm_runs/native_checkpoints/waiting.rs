//! Metadata-only waiting-approval snapshot validation for denial and expiry reconciliation.

use graphql_orm::graphql::orm::MutationContext;

use super::cohort::cohort;
use super::source::source;
use super::types::{NativeCheckError, NativeTurn, PendingPhase, conflict};
use crate::AiOrmBackend;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiRunCheckpointRecord,
};

/// Metadata-only snapshot proof for denial/expiry reconciliation; not an execution grant.
pub(crate) async fn waiting(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    candidate: &AiNativeApprovalCandidateRecord,
    checkpoint: &AiRunCheckpointRecord,
    budget: &AiBudgetReservationRecord,
    approval: &AiApprovalRecord,
) -> Result<(), NativeCheckError> {
    let source = source(
        tx,
        candidate,
        budget,
        checkpoint.provider_response_id.as_deref(),
    )
    .await?;
    if source.id != checkpoint.id
        || candidate.final_approval_id != Some(approval.id)
        || candidate.binding_hash != approval.binding_hash
        || candidate.preview_hash != approval.action_preview_hash
        || candidate.id != approval.tool_call_id
        || budget.session_id != approval.session_id
    {
        return Err(conflict());
    }
    cohort(
        tx,
        NativeTurn {
            run_id: source.run_id,
            attempt_id: source.attempt_id,
            generation: source.lease_generation,
            response_id: source
                .provider_response_id
                .as_deref()
                .ok_or_else(conflict)?,
            budget,
        },
        candidate,
        PendingPhase::Waiting,
        None,
    )
    .await?;
    Ok(())
}
