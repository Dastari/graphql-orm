//! Sequence-bounded session event timeline page reads.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;

use super::super::service::OrmAiSessionService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_transaction, record_scope};
use crate::persistence::{AiSessionEventRecord, AiSessionEventRecordWhereInput};
use crate::{AiError, AiSessionAction, AiSessionEventPage, AiSessionEventView, AiSessionId};

impl OrmAiSessionService {
    pub(in crate::orm_sessions) async fn session_event_page_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        after_sequence: i64,
        first: i64,
    ) -> Result<AiSessionEventPage, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if after_sequence < 0 || after_sequence > i64::from(i32::MAX) || !(1..=500).contains(&first)
        {
            return Err(AiError::InvalidInput("invalid event window".to_owned()));
        }
        // A client page follows the host's page maximum; `has_more` reports the rest.
        let first =
            crate::orm_read_bounds::client_page_limit(self.database.pagination_config(), first);
        let session = self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
            .ok_or(AiError::NotFound)?;
        let scope = record_scope(&session);
        let policy = self.protection_policy(principal, &scope).await?;
        let watermark = session.stream_head;
        let rows = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id.0),
                                ..Default::default()
                            }),
                            sequence: Some(IntFilter {
                                gt: Some(after_sequence as i32),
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
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        let mut expected_sequence = after_sequence.saturating_add(1);
        let reset_required = if after_sequence >= watermark {
            false
        } else if rows.is_empty() {
            true
        } else {
            rows.iter().any(|row| {
                let gap = row.session_id != session_id.0
                    || row.sequence != expected_sequence
                    || row.sequence > watermark;
                expected_sequence = row.sequence.saturating_add(1);
                gap
            })
        };
        if reset_required {
            return Ok(AiSessionEventPage {
                events: Vec::new(),
                watermark,
                has_more: false,
                reset_required: true,
            });
        }
        let mut rows = rows;
        rows.truncate(first as usize);
        // Session event sequences are allocated contiguously and the query is
        // capped at the previously captured stream head. Comparing the final
        // validated sequence with that watermark avoids an internal
        // `first + 1` request that the database pagination policy may clamp.
        let has_more = rows.last().is_some_and(|row| row.sequence < watermark);
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let payload = match crate::orm_runs::open_metadata_only_event(
                &row.event_type,
                &row.protected_payload,
            )? {
                Some(metadata) => metadata,
                None => {
                    self.open_value(
                        &policy,
                        content_context(
                            "graphql_orm_ai_session_events",
                            row.id,
                            "protected_payload",
                            &scope,
                        ),
                        &row.protected_payload,
                    )
                    .await?
                }
            };
            events.push(AiSessionEventView {
                id: row.id,
                sequence: row.sequence,
                event_type: row.event_type,
                run_id: row.run_id,
                correlation_id: row.correlation_id,
                payload: async_graphql::Json(payload),
                created_at: row.created_at,
            });
        }
        Ok(AiSessionEventPage {
            events,
            watermark,
            has_more,
            reset_required: false,
        })
    }
}
