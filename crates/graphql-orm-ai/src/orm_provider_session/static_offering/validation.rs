//! Transactional validation of the persisted run graph for native static-offering resets.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::load_and_validate_active_lease;
use crate::persistence::{
    AiApprovalRecord, AiRunCheckpointRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{AiRunLease, AiRunState};

// Dedicated native static-offering reset. Generic rebind reasons remain unchanged.

pub(in crate::orm_provider_session) async fn validate_static_reset_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    request: &crate::AiProviderStaticOfferingResetRequest,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    use crate::persistence::{
        AiBudgetReservationRecord, AiBudgetReservationRecordWhereInput, AiRunStepRecord,
    };
    let conflict = || OrmPublicError::new(OrmErrorCode::Conflict);
    let evidence = &request.evidence;
    let run =
        crate::orm_support::heap_future(|| load_and_validate_active_lease(tx, lease, now)).await?;
    if run.state != AiRunState::Running.as_str()
        || run.latest_checkpoint_id.is_some()
        || run.cancellation_request_id.is_some()
        || evidence.session_id != lease.session_id()
        || evidence.run_id != lease.run_id()
        || evidence.attempt_id != lease.attempt_id()
        || evidence.lease_generation != lease.lease_generation()
        || !crate::valid_sha256(&request.desired_offering_fingerprint)
    {
        return Err(conflict());
    }
    let checkpoint = crate::orm_support::heap_future(|| {
        tx.query::<AiRunCheckpointRecord>()
            .filter(crate::persistence::AiRunCheckpointRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(evidence.checkpoint_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(conflict)?;
    let call = crate::orm_support::heap_future(|| {
        tx.find_by_id::<AiToolCallRecord>(&evidence.tool_call_id)
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(conflict)?;
    let step = crate::orm_support::heap_future(|| {
        tx.find_by_id::<AiRunStepRecord>(&evidence.tool_call_id)
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(conflict)?;
    let approval = crate::orm_support::heap_future(|| {
        tx.find_by_id::<AiApprovalRecord>(&evidence.approval_id)
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(conflict)?;
    if checkpoint.run_id != run.id
        || checkpoint.attempt_id != lease.attempt_id()
        || checkpoint.lease_generation != lease.lease_generation()
        || checkpoint.checkpoint_kind != crate::orm_runs::native_checkpoints::OUTCOME_KIND
        || checkpoint.checkpoint_hash != evidence.checkpoint_hash
        || checkpoint.protected_state.is_none()
        || call.run_id != run.id
        || call.row_version != evidence.tool_row_version
        || call.lease_generation != lease.lease_generation()
        || !matches!(call.state.as_str(), "completed" | "execution_failed")
        || call.protected_result.is_none()
        || call.completed_at.is_none()
        || call.payload_purged_at.is_some()
        || call.approval_id != Some(approval.id)
        || step.run_id != run.id
        || step.lease_generation != lease.lease_generation()
        || step.state != call.state
        || step.finished_at.is_none()
        || approval.tool_call_id != call.id
        || approval.session_id != lease.session_id().0
        || approval.state != "consumed"
        || approval.maximum_uses != 1
        || approval.consumed_uses != 1
        || approval.consumed_at.is_none()
    {
        return Err(conflict());
    }
    // Query for any unsettled row directly: a default page cap must never turn a large
    // retained cohort into a falsely settled prefix.
    let unsettled_budget = crate::orm_support::heap_future(|| {
        tx.query::<AiBudgetReservationRecord>()
            .filter(AiBudgetReservationRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(run.id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    not_in: Some(vec![
                        crate::AiBudgetReservationState::Committed
                            .as_str()
                            .to_owned(),
                        crate::AiBudgetReservationState::Released
                            .as_str()
                            .to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?;
    let unsettled_call = crate::orm_support::heap_future(|| {
        tx.query::<AiToolCallRecord>()
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(run.id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    not_in: Some(vec!["completed".into(), "execution_failed".into()]),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?;
    if unsettled_budget.is_some() || unsettled_call.is_some() {
        return Err(conflict());
    }
    Ok(())
}
