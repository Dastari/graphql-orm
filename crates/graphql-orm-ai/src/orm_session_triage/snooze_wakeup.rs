use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::Int64Filter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, OrderDirection, TransactionMode};

use super::events::{SESSION_SNOOZE_WOKE_EVENT, append_triage_inbox_event};
use super::service::OrmAiSessionTriageService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, record_scope};
use crate::persistence::{
    AiSessionRecord, AiSessionTriageRecord, AiSessionTriageRecordOrderByInput,
    AiSessionTriageRecordWhereInput, UpdateAiSessionTriageRecordInput,
};
use crate::{AiError, AiSessionSnoozeWakeupReport, AiSessionSnoozeWakeupService};

enum SnoozeWakeCandidateOutcome {
    Woken,
    ClearedInactive,
    Conflicted,
    AlreadyHandled,
}

#[async_trait]
impl AiSessionSnoozeWakeupService for OrmAiSessionTriageService {
    async fn wake_expired_snoozes(&self) -> Result<AiSessionSnoozeWakeupReport, AiError> {
        let now = self.now_unix();
        let limit = i64::try_from(self.limits.maximum_snooze_wakeups_per_pass())
            .map_err(|_| AiError::PersistenceFailed)?;
        let candidates = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionTriageRecord>()
                        .filter(AiSessionTriageRecordWhereInput {
                            snoozed_until: Some(Int64Filter {
                                is_null: Some(false),
                                lte: Some(now),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiSessionTriageRecordOrderByInput {
                            snoozed_until: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        let mut report = AiSessionSnoozeWakeupReport {
            candidates_scanned: u32::try_from(candidates.len())
                .map_err(|_| AiError::PersistenceFailed)?,
            ..Default::default()
        };
        for candidate in candidates {
            let candidate_id = candidate.id;
            let outcome = self
                .database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let Some(current) = tx
                            .find_by_id::<AiSessionTriageRecord>(&candidate_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(SnoozeWakeCandidateOutcome::AlreadyHandled);
                        };
                        if current.snoozed_until.is_none_or(|until| until > now) {
                            return Ok(SnoozeWakeCandidateOutcome::AlreadyHandled);
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&current.session_id)
                            .await
                            .map_err(OrmPublicError::from)?;
                        let active_owner_session = session.filter(|session| {
                            session.state == "active"
                                && session.deleted_at.is_none()
                                && session.owner_principal_kind == current.principal_kind
                                && session.owner_subject == current.principal_subject
                        });
                        match active_owner_session {
                            Some(session) => {
                                let updated = tx
                                    .compare_and_swap::<AiSessionTriageRecord>(
                                        &current.id,
                                        current.row_version,
                                        AiSessionTriageRecordWhereInput::default(),
                                        UpdateAiSessionTriageRecordInput {
                                            snoozed_until: Some(None),
                                            last_snooze_wake_at: Some(Some(now)),
                                            last_updated_at: Some(now),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                    return Ok(SnoozeWakeCandidateOutcome::Conflicted);
                                }
                                append_triage_inbox_event(
                                    tx,
                                    &current.principal_kind,
                                    &current.principal_subject,
                                    record_scope(&session),
                                    session.id,
                                    SESSION_SNOOZE_WOKE_EVENT,
                                    "snooze_woke",
                                    "snooze_elapsed",
                                    now,
                                )
                                .await?;
                                Ok(SnoozeWakeCandidateOutcome::Woken)
                            }
                            None => {
                                let updated = tx
                                    .compare_and_swap::<AiSessionTriageRecord>(
                                        &current.id,
                                        current.row_version,
                                        AiSessionTriageRecordWhereInput::default(),
                                        UpdateAiSessionTriageRecordInput {
                                            snoozed_until: Some(None),
                                            last_updated_at: Some(now),
                                            ..Default::default()
                                        },
                                    )
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                    Ok(SnoozeWakeCandidateOutcome::ClearedInactive)
                                } else {
                                    Ok(SnoozeWakeCandidateOutcome::Conflicted)
                                }
                            }
                        }
                    })
                })
                .await;
            match outcome {
                Ok(SnoozeWakeCandidateOutcome::Woken) => report.sessions_woken += 1,
                Ok(SnoozeWakeCandidateOutcome::ClearedInactive) => {
                    report.sessions_cleared_inactive += 1;
                }
                Ok(SnoozeWakeCandidateOutcome::Conflicted) => report.sessions_conflicted += 1,
                Ok(SnoozeWakeCandidateOutcome::AlreadyHandled) => {}
                Err(error) if error.public_error().code == OrmErrorCode::Conflict => {
                    report.sessions_conflicted += 1;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Ok(report)
    }
}
