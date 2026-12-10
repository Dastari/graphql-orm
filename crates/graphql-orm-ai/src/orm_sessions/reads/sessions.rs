//! Session lookup, stream-head, and keyset-paginated session list reads.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use super::super::service::OrmAiSessionService;
use super::super::support::session_view;
use crate::orm_support::{map_orm, page_input, principal_identity, record_scope};
use crate::persistence::{AiRunRecord, AiSessionRecord, AiSessionRecordWhereInput};
use crate::{
    AiError, AiSessionAction, AiSessionConnection, AiSessionEdge, AiSessionId,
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

    pub(in crate::orm_sessions) async fn sessions_impl(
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

    pub(in crate::orm_sessions) async fn session_for_run_impl(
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

    pub(in crate::orm_sessions) async fn session_impl(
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
}
