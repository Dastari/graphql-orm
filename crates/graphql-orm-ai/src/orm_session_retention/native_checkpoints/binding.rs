//! Provider session binding historical-wait verification for native checkpoints.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiNativeApprovalCandidateRecord, AiRunCheckpointRetentionProjection,
    AiRunRecord,
};

pub(super) async fn verify_session_bindings(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    run: &AiRunRecord,
    rows: &[AiRunCheckpointRetentionProjection],
    source: &AiRunCheckpointRetentionProjection,
    candidate: &AiNativeApprovalCandidateRecord,
    approval: Option<&AiApprovalRecord>,
) -> Result<bool, OrmPublicError> {
    let bindings = tx
        .query::<AiProviderSessionBindingRecord>()
        .filter(AiProviderSessionBindingRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if bindings.len() > 1 {
        return Ok(false);
    }
    for binding in bindings {
        if binding.state == "deleted" {
            continue;
        }
        if binding.claimed_run_id == Some(run.id) {
            return Ok(false);
        }
        let exact_wait = candidate.final_approval_id.is_some()
            && binding.parked_wait_id == candidate.final_approval_id;
        let references_group = rows.iter().any(|row| {
            binding.parked_source_checkpoint_id == Some(row.id)
                || binding.parked_checkpoint_id == Some(row.id)
        });
        if exact_wait || references_group {
            // commit_turn preserves the reclaimed wait as audit metadata.
            // Only an idle, successfully committed binding makes it historical.
            if !exact_wait
                || binding.parked_source_checkpoint_id != Some(source.id)
                || binding.parked_source_checkpoint_fingerprint.as_deref()
                    != Some(source.checkpoint_hash.as_str())
                || binding.state != "active"
                || binding.parked_reclaimed_at.is_none()
                || binding.parked_wait_kind.as_deref() != Some("approval")
                || binding.claimed_run_id.is_some()
                || binding.claimed_attempt_id.is_some()
                || binding.claimed_run_lease_generation.is_some()
                || binding.claim_owner.is_some()
                || binding.claim_expires_at.is_some()
                || binding.last_run_id != Some(run.id)
                || binding.last_assistant_message_id.is_none()
                || binding.cleanup_owner.is_some()
                || binding.cleanup_lease_expires_at.is_some()
                || binding.cleanup_next_attempt_at.is_some()
                || binding.cleanup_reason_code.is_some()
                || run.state != "completed"
                || approval.is_none_or(|approval| approval.state != "consumed")
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}
