//! Message block window reads and reader-scoped entity-reference resolution.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::super::service::OrmAiSessionService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_orm, map_transaction, record_scope};
use crate::persistence::{AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord};
use crate::{AiError, AiMessageBlockView, AiSessionAction, AiSessionId};

impl OrmAiSessionService {
    pub(in crate::orm_sessions) async fn message_blocks_impl(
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
