//! Expired-lease transition selection from validated checkpoint classification.

use graphql_orm::graphql::errors::OrmPublicError;
use time::OffsetDateTime;

use super::super::super::types::AiRunServiceLimits;
use super::super::filtering::recovery_state_invalid;
use crate::AiRunState;
use crate::persistence::AiRunRecord;

/// Exact transition chosen for one expired active lease.
pub(in crate::orm_runs::recovery) struct ExpiredLeaseTransition {
    pub(in crate::orm_runs::recovery) next_state: AiRunState,
    pub(in crate::orm_runs::recovery) outcome_code: &'static str,
    pub(in crate::orm_runs::recovery) next_retry_count: i64,
    pub(in crate::orm_runs::recovery) next_attempt_at: Option<i64>,
    pub(in crate::orm_runs::recovery) provider_response_id: Option<String>,
}

pub(super) struct CheckpointClassification {
    pub(super) final_checkpoint: Option<Option<String>>,
    pub(super) adoptable_tool_batch: bool,
    pub(super) inherited_checkpoint: bool,
}

pub(super) fn select_expired_lease_transition(
    current: &AiRunRecord,
    current_state: AiRunState,
    now: OffsetDateTime,
    limits: AiRunServiceLimits,
    checkpoint: CheckpointClassification,
) -> Result<ExpiredLeaseTransition, OrmPublicError> {
    let CheckpointClassification {
        final_checkpoint,
        adoptable_tool_batch,
        inherited_checkpoint,
    } = checkpoint;
    if (final_checkpoint.is_some() && current_state != AiRunState::Running)
        || (adoptable_tool_batch
            && current_state != AiRunState::Running
            && !(inherited_checkpoint && current_state == AiRunState::Leased))
    {
        return Err(recovery_state_invalid());
    }
    let (next_state, outcome_code, next_retry_count, next_attempt_at, provider_response_id) =
        if let Some(provider_response_id) = final_checkpoint {
            (
                AiRunState::Completed,
                "lease_expired_after_output_persisted",
                current.retry_count,
                None,
                provider_response_id,
            )
        } else if adoptable_tool_batch {
            let retry_count =
                u32::try_from(current.retry_count).map_err(|_| recovery_state_invalid())?;
            if retry_count >= limits.maximum_run_retries {
                (
                    AiRunState::RecoveryRequired,
                    "checkpoint_adoption_retry_exhausted",
                    current.retry_count,
                    None,
                    None,
                )
            } else {
                (
                    AiRunState::RetryScheduled,
                    "checkpoint_adoption_ready",
                    current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(recovery_state_invalid)?,
                    Some(now.unix_timestamp()),
                    None,
                )
            }
        } else if current_state == AiRunState::Leased {
            let retry_count =
                u32::try_from(current.retry_count).map_err(|_| recovery_state_invalid())?;
            if retry_count >= limits.maximum_run_retries {
                (
                    AiRunState::Failed,
                    "lease_expired_retry_exhausted",
                    current.retry_count,
                    None,
                    None,
                )
            } else {
                (
                    AiRunState::RetryScheduled,
                    "lease_expired_before_start",
                    current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(recovery_state_invalid)?,
                    Some(now.unix_timestamp()),
                    None,
                )
            }
        } else {
            (
                AiRunState::RecoveryRequired,
                "lease_expired_after_start",
                current.retry_count,
                None,
                None,
            )
        };
    Ok(ExpiredLeaseTransition {
        next_state,
        outcome_code,
        next_retry_count,
        next_attempt_at,
        provider_response_id,
    })
}
