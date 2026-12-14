//! Expiry of approvals whose run can no longer use them.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiAuditEventRecordInput, UpdateAiApprovalRecordInput,
};

/// Expires one unconsumed approval via CAS and returns the updated record.
pub(crate) async fn expire_approval_record(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    session_id_filter: Option<Uuid>,
) -> Result<AiApprovalRecord, OrmPublicError> {
    let expired = crate::orm_support::heap_future(|| {
        tx.compare_and_swap::<AiApprovalRecord>(
            &approval.id,
            approval.row_version,
            AiApprovalRecordWhereInput {
                session_id: session_id_filter.map(|session_id| UuidFilter {
                    eq: Some(session_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some(approval.state.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiApprovalRecordInput {
                state: Some("expired".to_owned()),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    let ConditionalUpdateOutcome::Updated(updated) = expired else {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    };
    Ok(updated)
}

/// Expires every unconsumed (`pending`, `approved` or `resume_claimed`)
/// approval of a run that is closing for good, in the caller's transaction.
///
/// `resume_claimed` is included: an approved handoff whose worker dies before
/// consumption is closed by lease recovery, and the approval must not stay
/// claimable state forever.
///
/// Every terminal run transition calls this through
/// [`crate::orm_runs::append_terminal_run_event`], and cancellation calls it directly, so no
/// exit from `WaitingApproval` can leave an approval that a later decision or
/// approved claim would act on.
pub(crate) async fn expire_open_approvals_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
) -> Result<(), OrmPublicError> {
    const MAXIMUM_CALLS: usize = 4_096;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(MAXIMUM_CALLS as i64 + 1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if calls.len() > MAXIMUM_CALLS {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    for call in calls {
        let Some(approval_id) = call.approval_id else {
            continue;
        };
        let Some(approval) = tx
            .find_by_id::<AiApprovalRecord>(&approval_id)
            .await
            .map_err(OrmPublicError::from)?
        else {
            continue;
        };
        if approval.tool_call_id != call.id
            || approval.consumed_uses != 0
            || approval.consumed_at.is_some()
            || !matches!(
                approval.state.as_str(),
                "pending" | "approved" | "resume_claimed"
            )
        {
            continue;
        }
        expire_approval_record(tx, &approval, None).await?;
    }
    Ok(())
}

/// Expires an approved approval that can never be handed off and audits it.
pub(in crate::orm_runs) async fn expire_unclaimable_approval(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    worker_id: &str,
    reason_code: &str,
) -> Result<(), OrmPublicError> {
    let expired = tx
        .compare_and_swap::<AiApprovalRecord>(
            &approval.id,
            approval.row_version,
            AiApprovalRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some("approved".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiApprovalRecordInput {
                state: Some("expired".to_owned()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(expired, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.approval.expired".to_owned(),
        resource_kind: "ai_approval".to_owned(),
        resource_reference: approval.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id: approval.id.to_string(),
        causation_id: Some(approval.tool_call_id.to_string()),
        policy_version: Some(approval.policy_version.clone()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
