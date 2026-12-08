use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::events::{
    SESSION_SNOOZE_WOKE_EVENT, SESSION_TRIAGE_CHANGED_EVENT, append_triage_inbox_event,
};
use super::hooks::{SessionActiveRunStatus, session_active_run_status};
use super::service::OrmAiSessionTriageService;
use super::views::{
    build_triage_view, default_pin_order_key, normalize_pin_order_key, triage_record_id,
    visit_record_id,
};
use crate::orm_support::{map_transaction, principal_identity, record_scope};
use crate::persistence::{
    AiSessionRecord, AiSessionTriageRecord, AiSessionTriageRecordWhereInput, AiSessionVisitRecord,
    CreateAiSessionTriageRecordInput, UpdateAiSessionTriageRecordInput,
};
use crate::{
    AiError, AiSessionAction, AiSessionId, AiSessionSettledOverride, AiSessionTriageView,
    PinAiSessionInput, SnoozeAiSessionInput,
};

pub(super) enum TriageMutation {
    Settle,
    Unsettle,
    Pin { pin_order_key: Option<String> },
    Unpin,
    Snooze { snoozed_until: i64 },
    Unsnooze,
}

#[derive(Default)]
struct TriageFields {
    settled_at: Option<i64>,
    settled_override: Option<String>,
    unsettled_at: Option<i64>,
    pinned_at: Option<i64>,
    pin_order_key: Option<String>,
    snoozed_until: Option<i64>,
    last_snooze_wake_at: Option<i64>,
}

impl TriageFields {
    fn from_record(record: &AiSessionTriageRecord) -> Self {
        Self {
            settled_at: record.settled_at,
            settled_override: record.settled_override.clone(),
            unsettled_at: record.unsettled_at,
            pinned_at: record.pinned_at,
            pin_order_key: record.pin_order_key.clone(),
            snoozed_until: record.snoozed_until,
            last_snooze_wake_at: record.last_snooze_wake_at,
        }
    }
}

impl OrmAiSessionTriageService {
    pub(super) async fn pin_session_impl(
        &self,
        principal: &AuthPrincipal,
        input: PinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        let pin_order_key = input
            .pin_order_key
            .map(|key| normalize_pin_order_key(key, self.limits.maximum_pin_order_key_bytes()))
            .transpose()?;
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Pin { pin_order_key },
        )
        .await
    }

    pub(super) async fn snooze_session_impl(
        &self,
        principal: &AuthPrincipal,
        input: SnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        let now = self.now_unix();
        let max_until = now.saturating_add(self.limits.maximum_snooze_seconds());
        if input.snoozed_until <= now || input.snoozed_until > max_until {
            return Err(AiError::InvalidInput(
                "snooze timestamp must be in the future within the configured horizon".to_owned(),
            ));
        }
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Snooze {
                snoozed_until: input.snoozed_until,
            },
        )
        .await
    }

    pub(super) async fn mutate_active_triage(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        mutation: TriageMutation,
    ) -> Result<AiSessionTriageView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if session_id.0.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let session = self
            .visible_session(principal, session_id, AiSessionAction::Write)
            .await?
            .ok_or(AiError::NotFound)?;
        if session.state != "active" {
            return Err(AiError::Conflict);
        }
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let triage_id = triage_record_id(session.id, &principal_kind, &principal_subject);
        let visit_id = visit_record_id(session.id, &principal_kind, &principal_subject);
        let now = self.now_unix();
        let (session_record, triage_record, visit_record) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != principal_kind
                        || current_session.owner_subject != principal_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if current_session.state != "active" {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let existing = tx
                        .find_by_id::<AiSessionTriageRecord>(&triage_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let Some(record) = &existing
                        && (record.session_id != current_session.id
                            || record.principal_kind != principal_kind
                            || record.principal_subject != principal_subject)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }

                    let scope = record_scope(&current_session);
                    let mut next = existing
                        .as_ref()
                        .map(TriageFields::from_record)
                        .unwrap_or_default();
                    let inbox_event: Option<(&'static str, &'static str, &'static str)> =
                        match mutation {
                            TriageMutation::Settle => {
                                let run_status =
                                    session_active_run_status(tx, current_session.id, None).await?;
                                match run_status {
                                    SessionActiveRunStatus::PendingAttention => {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                    SessionActiveRunStatus::Working => {
                                        next.settled_at = None;
                                        next.settled_override = Some(
                                            AiSessionSettledOverride::PendingTurnEnd
                                                .as_str()
                                                .to_owned(),
                                        );
                                        next.unsettled_at = None;
                                        Some((
                                            SESSION_TRIAGE_CHANGED_EVENT,
                                            "settle_pending",
                                            "manual",
                                        ))
                                    }
                                    SessionActiveRunStatus::Idle => {
                                        let already_settled = next.settled_at.is_some()
                                            && next.settled_override.as_deref()
                                                == Some(AiSessionSettledOverride::Settled.as_str());
                                        if !already_settled {
                                            next.settled_at = Some(now);
                                            next.settled_override = Some(
                                                AiSessionSettledOverride::Settled
                                                    .as_str()
                                                    .to_owned(),
                                            );
                                            next.unsettled_at = None;
                                            Some((
                                                SESSION_TRIAGE_CHANGED_EVENT,
                                                "settled",
                                                "manual",
                                            ))
                                        } else {
                                            None
                                        }
                                    }
                                }
                            }
                            TriageMutation::Unsettle => {
                                let already_unsettled = next.settled_at.is_none()
                                    && next.settled_override.as_deref()
                                        == Some(AiSessionSettledOverride::Unsettled.as_str());
                                if !already_unsettled {
                                    next.settled_at = None;
                                    next.settled_override = Some(
                                        AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                                    );
                                    next.unsettled_at = Some(now);
                                    Some((SESSION_TRIAGE_CHANGED_EVENT, "unsettled", "manual"))
                                } else {
                                    None
                                }
                            }
                            TriageMutation::Pin { pin_order_key } => {
                                let pinned_at = next.pinned_at.unwrap_or(now);
                                let key = match pin_order_key {
                                    Some(key) => key,
                                    None => next.pin_order_key.clone().unwrap_or_else(|| {
                                        default_pin_order_key(pinned_at, current_session.id)
                                    }),
                                };
                                let unchanged = next.pinned_at == Some(pinned_at)
                                    && next.pin_order_key.as_deref() == Some(key.as_str());
                                next.pinned_at = Some(pinned_at);
                                next.pin_order_key = Some(key);
                                (!unchanged).then_some((
                                    SESSION_TRIAGE_CHANGED_EVENT,
                                    "pinned",
                                    "manual",
                                ))
                            }
                            TriageMutation::Unpin => {
                                let was_pinned =
                                    next.pinned_at.is_some() || next.pin_order_key.is_some();
                                next.pinned_at = None;
                                next.pin_order_key = None;
                                was_pinned.then_some((
                                    SESSION_TRIAGE_CHANGED_EVENT,
                                    "unpinned",
                                    "manual",
                                ))
                            }
                            TriageMutation::Snooze { snoozed_until } => {
                                let unchanged = next.snoozed_until == Some(snoozed_until);
                                next.snoozed_until = Some(snoozed_until);
                                (!unchanged).then_some((
                                    SESSION_TRIAGE_CHANGED_EVENT,
                                    "snoozed",
                                    "manual",
                                ))
                            }
                            TriageMutation::Unsnooze => {
                                let was_snoozed = next.snoozed_until.is_some();
                                if was_snoozed {
                                    next.snoozed_until = None;
                                    next.last_snooze_wake_at = Some(now);
                                    Some((SESSION_SNOOZE_WOKE_EVENT, "snooze_woke", "manual"))
                                } else {
                                    None
                                }
                            }
                        };

                    let saved = match (existing, inbox_event) {
                        (Some(record), None) => record,
                        (Some(record), Some((event_type, action, reason))) => {
                            let updated = tx
                                .compare_and_swap::<AiSessionTriageRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiSessionTriageRecordWhereInput::default(),
                                    UpdateAiSessionTriageRecordInput {
                                        settled_at: Some(next.settled_at),
                                        settled_override: Some(next.settled_override),
                                        unsettled_at: Some(next.unsettled_at),
                                        pinned_at: Some(next.pinned_at),
                                        pin_order_key: Some(next.pin_order_key),
                                        snoozed_until: Some(next.snoozed_until),
                                        last_snooze_wake_at: Some(next.last_snooze_wake_at),
                                        last_updated_at: Some(now),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let ConditionalUpdateOutcome::Updated(saved) = updated else {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            };
                            append_triage_inbox_event(
                                tx,
                                &principal_kind,
                                &principal_subject,
                                scope,
                                current_session.id,
                                event_type,
                                action,
                                reason,
                                now,
                            )
                            .await?;
                            saved
                        }
                        (None, None) => {
                            // No-op on a session without any triage record yet.
                            let visit = tx
                                .find_by_id::<AiSessionVisitRecord>(&visit_id)
                                .await
                                .map_err(OrmPublicError::from)?;
                            return Ok((current_session, None, visit));
                        }
                        (None, Some((event_type, action, reason))) => {
                            let inserted = tx
                                .insert::<AiSessionTriageRecord>(CreateAiSessionTriageRecordInput {
                                    id: triage_id,
                                    session_id: current_session.id,
                                    principal_kind: principal_kind.clone(),
                                    principal_subject: principal_subject.clone(),
                                    settled_at: next.settled_at,
                                    settled_override: next.settled_override,
                                    unsettled_at: next.unsettled_at,
                                    pinned_at: next.pinned_at,
                                    pin_order_key: next.pin_order_key,
                                    snoozed_until: next.snoozed_until,
                                    last_snooze_wake_at: next.last_snooze_wake_at,
                                    last_updated_at: now,
                                })
                                .await
                                .map_err(OrmPublicError::from)?;
                            append_triage_inbox_event(
                                tx,
                                &principal_kind,
                                &principal_subject,
                                scope,
                                current_session.id,
                                event_type,
                                action,
                                reason,
                                now,
                            )
                            .await?;
                            inserted
                        }
                    };
                    let visit = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((current_session, Some(saved), visit))
                })
            })
            .await
            .map_err(map_transaction)?;
        build_triage_view(
            &session_record,
            triage_record.as_ref(),
            visit_record.as_ref(),
            now,
        )
    }
}
