//! Owner-isolated keyset listing of active session attachments.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use super::super::service::OrmAiAttachmentService;
use super::super::support::attachment_view;
use crate::orm_support::{map_orm, page_input, principal_identity};
use crate::persistence::{AiAttachmentRecord, AiAttachmentRecordWhereInput};
use crate::{AiAttachmentConnection, AiAttachmentEdge, AiError, AiSessionAction, AiSessionId};

impl OrmAiAttachmentService {
    pub(super) async fn list_attachments(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiAttachmentConnection, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.visible_session(principal, session_id, AiSessionAction::Read)
            .await?;
        let (kind, subject) = principal_identity(principal);
        let connection = {
            let filter = AiAttachmentRecordWhereInput {
                owner_principal_kind: Some(StringFilter {
                    eq: Some(kind),
                    ..Default::default()
                }),
                owner_subject: Some(StringFilter {
                    eq: Some(subject.to_owned()),
                    ..Default::default()
                }),
                session_id: Some(UuidFilter {
                    eq: Some(session_id.0),
                    ..Default::default()
                }),
                deleted_at: Some(IntFilter {
                    is_null: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                page_input(&page, false),
                move |chunk| {
                    AiAttachmentRecord::keyset_connection_page(
                        &self.database,
                        filter.clone(),
                        chunk,
                    )
                },
            )
        }
        .await
        .map_err(map_orm)?;
        Ok(AiAttachmentConnection {
            edges: connection
                .edges
                .into_iter()
                .map(|edge| AiAttachmentEdge {
                    node: attachment_view(&edge.node),
                    cursor: edge.cursor,
                })
                .collect(),
            page_info: connection.page_info,
        })
    }
}
