//! Keyset-paginated session message preview reads.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use super::super::service::OrmAiSessionService;
use super::super::support::message_view;
use crate::message_preview::decode_message_preview;
use crate::orm_support::{content_context, map_orm, page_input, record_scope};
use crate::persistence::{AiMessageRecord, AiMessageRecordWhereInput};
use crate::{AiError, AiMessageConnection, AiMessageEdge, AiSessionAction, AiSessionId};

impl OrmAiSessionService {
    pub(in crate::orm_sessions) async fn messages_impl(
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
}
