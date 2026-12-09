//! Durable inbox event page reads, contiguity checks, authorization, and opening.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::TransactionMode;
use serde_json::Value;

use super::{OrmAiInboxService, inbox_stream_id};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction, principal_identity, record_scope};
use crate::persistence::{
    AiInboxEventRecord, AiInboxEventRecordWhereInput, AiInboxStreamRecord, AiSessionRecord,
};
use crate::{
    AiContentProtectionPolicy, AiError, AiInboxEventPage, AiInboxEventView, AiSessionAction,
    AiSessionId, ContentProtectionContext, ProtectedContentEnvelope,
};

impl OrmAiInboxService {
    pub(super) async fn event_page(
        &self,
        principal: &AuthPrincipal,
        after_sequence: i64,
        first: i64,
    ) -> Result<AiInboxEventPage, AiError> {
        if after_sequence < 0 || after_sequence > i64::from(i32::MAX) || !(1..=500).contains(&first)
        {
            return Err(AiError::InvalidInput(
                "invalid inbox event window".to_owned(),
            ));
        }
        // A client page follows the host's page maximum; `has_more` reports the rest.
        let first =
            crate::orm_read_bounds::client_page_limit(self.database.pagination_config(), first);
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let stream_id = inbox_stream_id(&principal_kind, &principal_subject);
        let (stream, rows) = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let stream = tx
                        .find_by_id::<AiInboxStreamRecord>(&stream_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(stream) = stream else {
                        return Ok((None, Vec::new()));
                    };
                    if stream.principal_kind != principal_kind
                        || stream.principal_subject != principal_subject
                        || stream.stream_head < 0
                        || stream.minimum_retained_sequence < 1
                        || stream.minimum_retained_sequence > stream.stream_head.saturating_add(1)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let watermark = stream.stream_head;
                    let rows = tx
                        .query::<AiInboxEventRecord>()
                        .filter(AiInboxEventRecordWhereInput {
                            principal_kind: Some(StringFilter {
                                eq: Some(principal_kind),
                                ..Default::default()
                            }),
                            principal_subject: Some(StringFilter {
                                eq: Some(principal_subject),
                                ..Default::default()
                            }),
                            sequence: Some(IntFilter {
                                gt: Some(i32::try_from(after_sequence).map_err(|_| {
                                    OrmPublicError::new(OrmErrorCode::InvalidInput)
                                })?),
                                lte: Some(i32::try_from(watermark).map_err(|_| {
                                    OrmPublicError::new(OrmErrorCode::InvalidInput)
                                })?),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(first)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((Some(stream), rows))
                })
            })
            .await
            .map_err(map_transaction)?;
        let Some(stream) = stream else {
            return Ok(AiInboxEventPage {
                events: Vec::new(),
                watermark: 0,
                has_more: false,
                reset_required: after_sequence != 0,
            });
        };
        if after_sequence.saturating_add(1) < stream.minimum_retained_sequence {
            return Ok(AiInboxEventPage {
                events: Vec::new(),
                watermark: stream.stream_head,
                has_more: false,
                reset_required: true,
            });
        }
        let mut rows = rows;
        rows.truncate(first as usize);
        if after_sequence < stream.stream_head && rows.is_empty() {
            return Ok(AiInboxEventPage {
                events: Vec::new(),
                watermark: stream.stream_head,
                has_more: false,
                reset_required: true,
            });
        }
        let mut expected_sequence = after_sequence.saturating_add(1);
        for row in &rows {
            if row.principal_kind != stream.principal_kind
                || row.principal_subject != stream.principal_subject
                || row.sequence <= after_sequence
                || row.sequence > stream.stream_head
            {
                return Err(AiError::PersistenceFailed);
            }
            if row.sequence != expected_sequence {
                return Ok(AiInboxEventPage {
                    events: Vec::new(),
                    watermark: stream.stream_head,
                    has_more: false,
                    reset_required: true,
                });
            }
            expected_sequence = row.sequence.saturating_add(1);
        }
        // Inbox sequences are contiguous within this exact principal stream,
        // and both rows and stream head were snapshotted in one transaction.
        // The final validated sequence therefore proves whether the captured
        // replay window has more data without querying past the ORM limit.
        let has_more = rows
            .last()
            .is_some_and(|row| row.sequence < stream.stream_head);
        let mut retained_payloads = Vec::with_capacity(rows.len());
        for row in &rows {
            match (&row.protected_payload, row.payload_purged_at) {
                (Some(payload), None) => retained_payloads.push(payload.clone()),
                (None, Some(_)) => {
                    return Ok(AiInboxEventPage {
                        events: Vec::new(),
                        watermark: stream.stream_head,
                        has_more: false,
                        reset_required: true,
                    });
                }
                (Some(_), Some(_)) | (None, None) => {
                    return Err(AiError::PersistenceFailed);
                }
            }
        }
        let mut events = Vec::with_capacity(rows.len());
        for (row, protected_payload) in rows.into_iter().zip(retained_payloads) {
            let session_id = row.session_id.ok_or(AiError::PersistenceFailed)?;
            let session = AiSessionRecord::find_by_id(&self.database, &session_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Forbidden)?;
            if session.owner_principal_kind != stream.principal_kind
                || session.owner_subject != stream.principal_subject
            {
                return Err(AiError::Forbidden);
            }
            let scope = record_scope(&session);
            if !self
                .access_policy
                .can_access_session(principal, AiSessionId(session_id), AiSessionAction::Read)
                .await
                .is_allowed()
                || !self
                    .access_policy
                    .can_access_scope(principal, &scope, AiSessionAction::Read)
                    .await
                    .is_allowed()
            {
                return Err(AiError::Forbidden);
            }
            let policy = self.protection_policy.resolve(principal, &scope).await?;
            if !policy.ready || policy.scope != scope {
                return Err(AiError::RuntimeNotReady);
            }
            let payload = match crate::orm_runs::open_terminal_event_metadata(
                &row.event_type,
                &protected_payload,
            )? {
                Some(metadata) => metadata,
                None => match crate::orm_session_triage::open_triage_inbox_event_metadata(
                    &row.event_type,
                    &protected_payload,
                )? {
                    Some(metadata) => metadata,
                    None => {
                        self.open_value(
                            &policy,
                            ContentProtectionContext {
                                entity: "graphql_orm_ai_inbox_events".to_owned(),
                                row_id: row.id.to_string(),
                                field: "protected_payload".to_owned(),
                                scope,
                            },
                            &protected_payload,
                        )
                        .await?
                    }
                },
            };
            events.push(AiInboxEventView {
                id: row.id,
                sequence: row.sequence,
                session_id,
                event_type: row.event_type,
                payload: async_graphql::Json(payload),
                created_at: row.created_at,
            });
        }
        Ok(AiInboxEventPage {
            events,
            watermark: stream.stream_head,
            has_more,
            reset_required: false,
        })
    }

    async fn open_value(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &Value,
    ) -> Result<Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.content_protector
            .open(policy, &context, &envelope)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })
    }
}
