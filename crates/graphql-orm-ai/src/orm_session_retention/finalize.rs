use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::service::OrmAiSessionRetentionService;
use super::stored_responses;
use super::support::{
    MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS, MAXIMUM_SESSION_VISIT_DELETES_PER_PASS,
    MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS, bounded_retention_rows, delete_ids_exact,
    retention_query_page_size,
};
use super::validation::{
    run_state_is_retention_closed, session_scope, valid_policy, validate_session,
};
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
use crate::{AiError, AiRunState};

impl OrmAiSessionRetentionService {
    pub(super) async fn finalize_deleted_session(
        &self,
        session_id: Uuid,
        now: i64,
    ) -> Result<bool, AiError> {
        let retention_query_page_size = retention_query_page_size(&self.database)?;
        let run_limit = i64::try_from(self.limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        let message_limit = i64::try_from(self.limits.maximum_messages_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid message limit".to_owned()))?;
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_session(&session)?;
                    if session.state != "deleting" {
                        return Ok(false);
                    }
                    let deleted_at = session
                        .deleted_at
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let scope = session_scope(&session);
                    let exact_scope_key = crate::ai_scope_key(&scope);
                    let policies = tx
                        .query::<AiRetentionPolicyRecord>()
                        .filter(AiRetentionPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(exact_scope_key.clone()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if policies.len() != 1 {
                        return Ok(false);
                    }
                    let policy = &policies[0];
                    if !valid_policy(policy, &scope, &exact_scope_key)
                        || deleted_at
                            .checked_add(policy.deleted_content_purge_seconds)
                            .is_none_or(|cutoff| cutoff > now)
                    {
                        return Ok(false);
                    }

                    let remaining_provider_sessions = tx
                        .query::<AiProviderSessionBindingRecord>()
                        .filter(AiProviderSessionBindingRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !remaining_provider_sessions.is_empty() {
                        return Ok(false);
                    }
                    // Every retained provider response must have been handed
                    // to the stored-response ledger's deletion first.
                    if stored_responses::session_has_retained_responses(tx, session_id).await? {
                        return Ok(false);
                    }

                    let remaining_events = tx
                        .query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_inbox = tx
                        .query::<AiInboxEventRecord>()
                        .filter(AiInboxEventRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            payload_purged_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_context = tx
                        .query::<AiContextCheckpointRecord>()
                        .filter(AiContextCheckpointRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_message_content = tx
                        .query::<AiMessageRecord>()
                        .filter(AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            content_purged_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_attachments = tx
                        .query::<AiAttachmentRecord>()
                        .filter(AiAttachmentRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_subscription_waiters = tx
                        .query::<AiSubscriptionWaiterRecord>()
                        .filter(AiSubscriptionWaiterRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !remaining_events.is_empty()
                        || !remaining_inbox.is_empty()
                        || !remaining_context.is_empty()
                        || !remaining_message_content.is_empty()
                        || !remaining_attachments.is_empty()
                        || !remaining_subscription_waiters.is_empty()
                    {
                        return Ok(false);
                    }

                    let maximum_messages = usize::try_from(message_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let messages = bounded_retention_rows!(
                        tx,
                        AiMessageRecord,
                        AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        maximum_messages,
                        retention_query_page_size
                    );
                    if messages.overflowed
                        || i64::try_from(messages.rows.len()).ok() != Some(session.message_head)
                    {
                        return Ok(false);
                    }
                    for (index, message) in messages.rows.iter().enumerate() {
                        let expected_sequence = i64::try_from(index)
                            .ok()
                            .and_then(|index| index.checked_add(1));
                        if message.id.is_nil()
                            || message.session_id != session_id
                            || Some(message.sequence) != expected_sequence
                            || message.protected_preview.is_some()
                            || message.block_count != 0
                            || message.content_purged_at.is_none()
                            || message.completion_state != "complete"
                            || message.finalized_at.is_none()
                        {
                            return Ok(false);
                        }
                        let blocks = tx
                            .query::<AiMessageBlockRecord>()
                            .filter(AiMessageBlockRecordWhereInput {
                                message_id: Some(UuidFilter {
                                    eq: Some(message.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !blocks.is_empty() {
                            return Ok(false);
                        }
                    }

                    let maximum_runs = usize::try_from(run_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let runs = bounded_retention_rows!(
                        tx,
                        AiRunRecord,
                        AiRunRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        maximum_runs,
                        retention_query_page_size
                    );
                    if runs.overflowed
                        || runs.rows.iter().any(|run| {
                            run.id.is_nil()
                                || run.session_id != session_id
                                || run.lease_generation < 0
                                || run.latest_checkpoint_id.is_some()
                                || !AiRunState::from_persisted(&run.state)
                                    .is_some_and(run_state_is_retention_closed)
                        })
                    {
                        return Ok(false);
                    }
                    let run_ids = runs.rows.iter().map(|run| run.id).collect::<Vec<_>>();
                    if !run_ids.is_empty() {
                        let remaining_checkpoints = tx
                            .project::<AiRunCheckpointRetentionProjection>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                run_id: Some(UuidFilter {
                                    in_list: Some(run_ids.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !remaining_checkpoints.is_empty() {
                            return Ok(false);
                        }
                        let remaining_adoptions = tx
                            .query::<AiSubscriptionWaitAdoptionRecord>()
                            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                                run_id: Some(UuidFilter {
                                    in_list: Some(run_ids),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !remaining_adoptions.is_empty() {
                            return Ok(false);
                        }
                    }

                    let title_work = tx
                        .query::<AiSessionTitleWorkRecord>()
                        .filter(AiSessionTitleWorkRecordWhereInput {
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
                    if title_work.len() > 1 {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    for work in title_work {
                        if !tx
                            .delete_by_id::<AiSessionTitleWorkRecord>(&work.id)
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                    }

                    let title_mutations = tx
                        .query::<AiSessionTitleMutationRecord>()
                        .filter(AiSessionTitleMutationRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let mutation_page_was_full = i64::try_from(title_mutations.len()).ok()
                        == Some(MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS);
                    if !title_mutations.is_empty() {
                        let title_mutation_ids = title_mutations
                            .into_iter()
                            .map(|mutation| mutation.id)
                            .collect::<Vec<_>>();
                        delete_ids_exact::<AiSessionTitleMutationRecord>(tx, &title_mutation_ids)
                            .await?;
                        if !mutation_page_was_full {
                            let remaining = tx
                                .query::<AiSessionTitleMutationRecord>()
                                .filter(AiSessionTitleMutationRecordWhereInput {
                                    session_id: Some(UuidFilter {
                                        eq: Some(session_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !remaining.is_empty() {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                        }
                    }
                    if mutation_page_was_full {
                        return Ok(false);
                    }
                    let triage_rows = tx
                        .query::<AiSessionTriageRecord>()
                        .filter(AiSessionTriageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let triage_page_was_full = i64::try_from(triage_rows.len()).ok()
                        == Some(MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS);
                    let triage_ids = triage_rows
                        .into_iter()
                        .map(|triage| triage.id)
                        .collect::<Vec<_>>();
                    delete_ids_exact::<AiSessionTriageRecord>(tx, &triage_ids).await?;
                    if triage_page_was_full {
                        return Ok(false);
                    }
                    let visit_rows = tx
                        .query::<AiSessionVisitRecord>()
                        .filter(AiSessionVisitRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(MAXIMUM_SESSION_VISIT_DELETES_PER_PASS)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let visit_page_was_full = i64::try_from(visit_rows.len()).ok()
                        == Some(MAXIMUM_SESSION_VISIT_DELETES_PER_PASS);
                    let visit_ids = visit_rows
                        .into_iter()
                        .map(|visit| visit.id)
                        .collect::<Vec<_>>();
                    delete_ids_exact::<AiSessionVisitRecord>(tx, &visit_ids).await?;
                    if visit_page_was_full {
                        return Ok(false);
                    }
                    if session.title.trim().is_empty() {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &session.id,
                            session.row_version,
                            AiSessionRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some("deleting".to_owned()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiSessionRecordInput {
                                title: Some(String::new()),
                                state: Some("deleted".to_owned()),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "session-retention".to_owned(),
                        action: "finalize_session_deletion".to_owned(),
                        resource_kind: "ai_session".to_owned(),
                        resource_reference: session_id.to_string(),
                        outcome: "allowed".to_owned(),
                        reason_code: "session_content_dependencies_exhausted".to_owned(),
                        correlation_id: Uuid::new_v4().to_string(),
                        causation_id: None,
                        policy_version: Some(format!("{}:{}", policy.id, policy.row_version)),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(true)
                })
            })
            .await;
        match result {
            Ok(finalized) => Ok(finalized),
            Err(error) if error.public_error().code == OrmErrorCode::Conflict => Ok(false),
            Err(error) => Err(map_transaction(error)),
        }
    }
}
