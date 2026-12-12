//! Message page and message block reads.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::service::OrmAiSessionService;
use super::support::message_view;
use crate::message_preview::decode_message_preview;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_orm, map_transaction, page_input, record_scope};
use crate::persistence::{
    AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord,
    AiMessageRecordWhereInput,
};
use crate::{
    AiError, AiMessageBlockView, AiMessageConnection, AiMessageEdge, AiSessionAction, AiSessionId,
};

impl OrmAiSessionService {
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
}
