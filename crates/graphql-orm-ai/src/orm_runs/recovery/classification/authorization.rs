//! Tool-call authorization and run-step verification for adoptable tool batches.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::MutationContext;

use super::super::filtering::{missing_linked_row, recovery_state_invalid};
use crate::AiOrmBackend;
use crate::persistence::{AiApprovalRecord, AiRunRecord, AiRunStepRecord, AiToolCallRecord};

pub(super) async fn verify_tool_call_authorization_and_steps(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    source_generation: i64,
    supervised: bool,
    relevant: &[&AiToolCallRecord],
    filtering_excluded: bool,
) -> Result<(), OrmPublicError> {
    for &call in relevant {
        let authorization_matches = if supervised {
            let Some(approval_id) = call.approval_id else {
                return Err(recovery_state_invalid());
            };
            let approval = tx
                .find_by_id::<AiApprovalRecord>(&approval_id)
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(|| missing_linked_row(filtering_excluded))?;
            matches!(
                call.risk.as_str(),
                "low_risk_write" | "non_idempotent_write" | "high_impact"
            ) && approval.tool_call_id == call.id
                && approval.session_id == current.session_id
                && approval.state == "consumed"
                && approval.maximum_uses == 1
                && approval.consumed_uses == 1
                && approval.consumed_at.is_some()
                && approval.argument_hash == call.argument_hash
                && approval.tool_fingerprint == call.tool_fingerprint
                && call.authorization_policy_version.as_deref()
                    == Some(approval.policy_version.as_str())
                && call.authorization_state_digest.as_deref()
                    == Some(approval.authorization_state_digest.as_str())
        } else {
            call.risk == "read_only" && call.approval_id.is_none()
        };
        let step = tx
            .find_by_id::<AiRunStepRecord>(&call.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(|| missing_linked_row(filtering_excluded))?;
        if step.run_id != current.id
            || step.lease_generation != source_generation
            || step.state != call.state
            || step.finished_at.is_none()
            || !authorization_matches
        {
            return Err(recovery_state_invalid());
        }
    }
    Ok(())
}
