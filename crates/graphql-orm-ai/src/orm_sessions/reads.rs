use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::service::OrmAiSessionService;
use super::support::{message_view, session_view};
use crate::message_preview::decode_message_preview;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{
    content_context, map_orm, map_transaction, page_input, principal_identity, record_scope,
};
use crate::persistence::{
    AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord,
    AiMessageRecordWhereInput, AiRunRecord, AiSessionEventRecord, AiSessionEventRecordWhereInput,
    AiSessionRecord, AiSessionRecordWhereInput,
};
use crate::{
    AiError, AiMessageBlockView, AiMessageConnection, AiMessageEdge, AiSessionAction,
    AiSessionConnection, AiSessionEdge, AiSessionEventPage, AiSessionEventView, AiSessionId,
    AiSessionService as _, AiSessionView,
};

impl OrmAiSessionService {
    /// Returns the session's current durable stream head for an authorized
    /// owner, or `None` when the session is not visible.
    ///
    /// This is the bounded head-sequence read used as the durable fallback for
    /// live delivery. It exists so a subscriber does not depend solely on the
    /// process-local wakeup channel: a dropped or missed in-process hint is
    /// otherwise unrecoverable. It reads one row and opens no protected
    /// content.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for a policy denial or persistence
    /// failure.
    pub async fn session_stream_head(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<i64>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        Ok(self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
            .map(|record| record.stream_head))
    }

    pub(super) async fn sessions_impl(
        &self,
        principal: &AuthPrincipal,
        page: ValidatedKeysetConnection,
    ) -> Result<AiSessionConnection, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let (kind, subject) = principal_identity(principal);
        if !(1..=200).contains(&page.limit) {
            return Err(AiError::InvalidInput(
                "invalid session activity page size".to_owned(),
            ));
        }
        for _ in 0..3 {
            let before = self.inbox_head(&kind, subject).await?;
            let connection = {
                let filter = AiSessionRecordWhereInput {
                    owner_principal_kind: Some(StringFilter {
                        eq: Some(kind.clone()),
                        ..Default::default()
                    }),
                    owner_subject: Some(StringFilter {
                        eq: Some(subject.to_owned()),
                        ..Default::default()
                    }),
                    state: Some(StringFilter {
                        in_list: Some(vec!["active".to_owned(), "archived".to_owned()]),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    page_input(&page, false),
                    move |chunk| {
                        AiSessionRecord::keyset_connection_page(
                            &self.database,
                            filter.clone(),
                            chunk,
                        )
                    },
                )
            }
            .await
            .map_err(map_orm)?;

            let mut edges = Vec::with_capacity(connection.edges.len());
            for edge in connection.edges {
                if !self
                    .access_policy
                    .can_access_scope(principal, &record_scope(&edge.node), AiSessionAction::List)
                    .await
                    .is_allowed()
                {
                    continue;
                }
                edges.push(AiSessionEdge {
                    node: session_view(&edge.node)?,
                    cursor: edge.cursor,
                });
            }
            let mut page_info = connection.page_info;
            page_info.total_count = None;
            let sessions = crate::orm_session_activity::session_activity(
                &self.database,
                &kind,
                subject,
                &edges,
            )
            .await?;
            let after = self.inbox_head(&kind, subject).await?;
            if before != after {
                continue;
            }
            return Ok(AiSessionConnection {
                edges,
                page_info,
                activity_snapshot: crate::AiSessionActivitySnapshot {
                    inbox_watermark: after,
                    sessions,
                },
            });
        }
        Err(AiError::Conflict)
    }

    pub(super) async fn session_for_run_impl(
        &self,
        principal: &AuthPrincipal,
        run_id: crate::AiRunId,
    ) -> Result<Option<AiSessionView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let Some(run) = AiRunRecord::find_by_id(&self.database, &run_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        self.session(principal, AiSessionId(run.session_id)).await
    }

    pub(super) async fn session_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.visible_session(principal, session_id, AiSessionAction::Read)
            .await?
            .as_ref()
            .map(session_view)
            .transpose()
    }

    pub(super) async fn messages_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiMessageConnection, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let session = self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
            .ok_or(AiError::NotFound)?;
        let scope = record_scope(&session);
        let policy = self.protection_policy(principal, &scope).await?;
        let connection = {
            let filter = AiMessageRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id.0),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                page_input(&page, false),
                move |chunk| {
                    AiMessageRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;

        let mut edges = Vec::with_capacity(connection.edges.len());
        for edge in connection.edges {
            let content_purged = edge.node.content_purged_at.is_some();
            let preview = if content_purged {
                if edge.node.protected_preview.is_some() || edge.node.block_count != 0 {
                    return Err(AiError::PersistenceFailed);
                }
                "Content removed by retention policy".to_owned()
            } else {
                let protected_preview = edge
                    .node
                    .protected_preview
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?;
                let opened = self
                    .open_value(
                        &policy,
                        content_context(
                            "graphql_orm_ai_messages",
                            edge.node.id,
                            "protected_preview",
                            &scope,
                        ),
                        protected_preview,
                    )
                    .await?;
                decode_message_preview(opened, self.limits.maximum_preview_bytes)?
            };
            edges.push(AiMessageEdge {
                node: message_view(&edge.node, preview, content_purged),
                cursor: edge.cursor,
            });
        }
        Ok(AiMessageConnection {
            edges,
            page_info: connection.page_info,
        })
    }

    pub(super) async fn message_blocks_impl(
        &self,
        principal: &AuthPrincipal,
        message_id: Uuid,
        after_block_index: Option<i64>,
        first: i64,
    ) -> Result<Vec<AiMessageBlockView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if !(1..=100).contains(&first)
            || after_block_index.is_some_and(|value| value < 0 || value > i64::from(i32::MAX))
        {
            return Err(AiError::InvalidInput(
                "invalid message-block window".to_owned(),
            ));
        }
        // A client page follows the host's page maximum.
        let first =
            crate::orm_read_bounds::client_page_limit(self.database.pagination_config(), first);
        let message = AiMessageRecord::find_by_id(&self.database, &message_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(message.session_id),
                AiSessionAction::Read,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        if message.content_purged_at.is_some() {
            if message.protected_preview.is_some() || message.block_count != 0 {
                return Err(AiError::PersistenceFailed);
            }
            return Ok(Vec::new());
        }
        if message.protected_preview.is_none() {
            return Err(AiError::PersistenceFailed);
        }
        let scope = record_scope(&session);
        let policy = self.protection_policy(principal, &scope).await?;
        let block_after = after_block_index.map(|value| IntFilter {
            gt: Some(value as i32),
            ..Default::default()
        });
        let rows = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiMessageBlockRecord>()
                        .filter(AiMessageBlockRecordWhereInput {
                            message_id: Some(UuidFilter {
                                eq: Some(message_id),
                                ..Default::default()
                            }),
                            block_index: block_after,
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

        let mut views = Vec::with_capacity(rows.len());
        let mut reference_views = Vec::new();
        for row in rows {
            let content = self
                .open_value(
                    &policy,
                    content_context(
                        "graphql_orm_ai_message_blocks",
                        row.id,
                        "protected_content",
                        &scope,
                    ),
                    &row.protected_content,
                )
                .await?;
            if crate::is_entity_reference_block_kind(&row.block_kind) {
                // The stored content is a handle. What the reader sees is
                // resolved below, for this reader, now.
                let handle = crate::entity_references::stored_handle(&content)
                    .ok_or(AiError::PersistenceFailed)?;
                reference_views.push((views.len(), handle));
            }
            views.push(AiMessageBlockView {
                id: row.id,
                message_id: row.message_id,
                block_index: row.block_index,
                kind: row.block_kind,
                content: async_graphql::Json(content),
                byte_count: row.byte_count,
                line_count: row.line_count,
            });
        }
        let handles = reference_views
            .iter()
            .map(|(_, handle)| handle.clone())
            .collect::<Vec<_>>();
        let resolved = self
            .resolve_entity_references_for_use(principal, &scope, handles)
            .await;
        for ((position, _), used) in reference_views.into_iter().zip(resolved) {
            views[position].content = async_graphql::Json(used.view_content());
        }
        Ok(views)
    }

    pub(super) async fn session_event_page_impl(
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
