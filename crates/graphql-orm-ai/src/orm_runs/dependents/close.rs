//! Terminal dependent closure for active approvals and parked provider sessions.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use super::expire_open_approvals_of_run;
use crate::AiOrmBackend;
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{AiAuditEventRecord, AiRunRecord, CreateAiAuditEventRecordInput};

/// Closes everything that only a live run may still use, in the caller's
/// transaction: every unconsumed approval, and a provider session parked on
/// the run's wait.
///
/// Every terminal run transition calls this through
/// `append_terminal_run_event`; cancellation and the quarantine paths, which
/// write no terminal event, call it directly.
pub(crate) async fn close_run_dependents(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    expire_open_approvals_of_run(tx, run.id).await?;
    crate::orm_support::heap_future(|| close_parked_provider_session_of_run(tx, run)).await
}

/// Moves a provider session parked on `run`'s wait to exact-reference cleanup
/// because the run closed.
///
/// Without this, cleanup could learn that the run closed only by reading the
/// run of every parked binding, which no bounded SQL predicate can express.
/// The binding now reaches the ordinary `cleanup_required` scan bucket in the
/// same transaction that closes the run.
async fn close_parked_provider_session_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    const REASON: &str = "provider_session_parked_wait_closed";
    let bindings = crate::orm_support::heap_future(|| {
        tx.query::<AiProviderSessionBindingRecord>()
            .filter(
                crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(run.session_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .internal_limit(2)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    for binding in bindings {
        if binding.state != crate::AiProviderSessionState::ParkedWait.as_str()
            || binding.claimed_run_id != Some(run.id)
        {
            continue;
        }
        let outcome = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiProviderSessionBindingRecord>(
                &binding.id,
                binding.row_version,
                crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some(
                            crate::AiProviderSessionState::ParkedWait
                                .as_str()
                                .to_owned(),
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                crate::orm_provider_session::UpdateAiProviderSessionBindingRecordInput {
                    state: Some(
                        crate::AiProviderSessionState::CleanupRequired
                            .as_str()
                            .to_owned(),
                    ),
                    last_run_id: Some(Some(run.id)),
                    claimed_run_id: Some(None),
                    claimed_attempt_id: Some(None),
                    claimed_run_lease_generation: Some(None),
                    claim_owner: Some(None),
                    claim_expires_at: Some(None),
                    cleanup_owner: Some(None),
                    cleanup_lease_expires_at: Some(None),
                    cleanup_next_attempt_at: Some(Some(0)),
                    cleanup_reason_code: Some(Some(REASON.to_owned())),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        crate::orm_support::heap_future(|| {
            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                actor_principal_kind: "system".to_owned(),
                actor_subject: "provider-session-lifecycle".to_owned(),
                action: "ai.provider_session.cleanup_required".to_owned(),
                resource_kind: "ai_provider_session".to_owned(),
                resource_reference: binding.id.to_string(),
                outcome: "allowed".to_owned(),
                reason_code: REASON.to_owned(),
                correlation_id: binding.id.to_string(),
                causation_id: Some(run.id.to_string()),
                policy_version: None,
            })
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    Ok(())
}
