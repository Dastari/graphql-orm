use std::collections::{HashMap, HashSet};

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::super::service::OrmAiApprovalService;
use super::super::support::principal_tenant_permits;
use super::super::types::APPROVAL_BATCH_LOOKUP_SIZE;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction, page_input, record_scope};
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiSessionRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{
    AiApprovalAction, AiApprovalConnection, AiApprovalEdge, AiApprovalId, AiApprovalView, AiError,
    AiSessionId,
};

impl OrmAiApprovalService {
    async fn load_approval_context(
        &self,
        call_ids: Vec<Uuid>,
    ) -> Result<(HashMap<Uuid, AiToolCallRecord>, HashMap<Uuid, AiRunRecord>), AiError> {
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let mut calls_by_id = HashMap::with_capacity(call_ids.len());
                    for chunk in call_ids.chunks(APPROVAL_BATCH_LOOKUP_SIZE) {
                        let limit = i64::try_from(chunk.len())
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let rows = tx
                            .query::<AiToolCallRecord>()
                            .filter(AiToolCallRecordWhereInput {
                                id: Some(UuidFilter {
                                    in_list: Some(chunk.to_vec()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        for call in rows {
                            calls_by_id.insert(call.id, call);
                        }
                    }
                    let run_ids = calls_by_id
                        .values()
                        .map(|call| call.run_id)
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .collect::<Vec<_>>();
                    let mut runs_by_id = HashMap::with_capacity(run_ids.len());
                    for chunk in run_ids.chunks(APPROVAL_BATCH_LOOKUP_SIZE) {
                        let limit = i64::try_from(chunk.len())
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let rows = tx
                            .query::<AiRunRecord>()
                            .filter(AiRunRecordWhereInput {
                                id: Some(UuidFilter {
                                    in_list: Some(chunk.to_vec()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        for run in rows {
                            runs_by_id.insert(run.id, run);
                        }
                    }
                    Ok((calls_by_id, runs_by_id))
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn list_approvals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiApprovalConnection, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting" || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !principal_tenant_permits(&principal, &scope)
            || !self
                .access_policy
                .can_access_approval(&principal, &scope, session_id, AiApprovalAction::Read)
                .await
        {
            return Err(AiError::NotFound);
        }
        let connection = {
            let filter = AiApprovalRecordWhereInput {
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
                    AiApprovalRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let mut edges = Vec::with_capacity(connection.edges.len());
        if !connection.edges.is_empty() {
            let policy = self.protection_policy(&principal, &scope).await?;
            let call_ids = connection
                .edges
                .iter()
                .map(|edge| edge.node.tool_call_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let (calls_by_id, runs_by_id) = self.load_approval_context(call_ids).await?;
            for edge in connection.edges {
                if edge.node.session_id != session_id.0 {
                    continue;
                }
                match self
                    .view_in_authorized_session(
                        &principal,
                        session_id,
                        &scope,
                        &policy,
                        &edge.node,
                        &calls_by_id,
                        &runs_by_id,
                    )
                    .await
                {
                    Ok(node) => edges.push(AiApprovalEdge {
                        node,
                        cursor: edge.cursor,
                    }),
                    Err(AiError::NotFound | AiError::Forbidden) => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        let mut page_info = connection.page_info;
        page_info.total_count = None;
        Ok(AiApprovalConnection { edges, page_info })
    }

    pub(super) async fn get_approval(
        &self,
        principal: &AuthPrincipal,
        approval_id: AiApprovalId,
    ) -> Result<Option<AiApprovalView>, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let Some(record) = AiApprovalRecord::find_by_id(&self.database, &approval_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        match self.view(&principal, &record).await {
            Ok(view) => Ok(Some(view)),
            Err(AiError::NotFound | AiError::Forbidden) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
