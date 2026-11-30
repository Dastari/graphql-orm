//! ORM-backed authenticated usage reporting.

use crate::AiOrmBackend;
use crate::orm_support::{map_usage, page_input, principal_identity};
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use crate::persistence::*;
use crate::{
    AiError, AiScope, AiUsageAccessPolicy, AiUsageConnection, AiUsageEdge, AiUsageFilter,
    AiUsageReadAccess, AiUsageService, AiUsageView,
};

/// ORM-backed bounded provider-usage reporting.
///
/// The service exposes only append-oriented usage facts and never raw provider
/// payloads, transcript content, tool arguments/results, pricing secrets, or
/// reservation counter internals. Host policy chooses current-principal-only
/// or exact-scope visibility for each request.
pub struct OrmAiUsageService {
    database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiUsageAccessPolicy>,
}

impl OrmAiUsageService {
    /// Creates an authenticated usage service over the AI ORM database.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiUsageAccessPolicy>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            access_policy,
        }
    }
}

#[async_trait]
impl AiUsageService for OrmAiUsageService {
    async fn usage(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        filter: AiUsageFilter,
        page: ValidatedKeysetConnection,
    ) -> Result<AiUsageConnection, AiError> {
        validate_scope(&scope)?;
        if let Some(tenant_id) = principal.tenant_id()
            && scope.tenant_id.as_deref() != Some(tenant_id)
        {
            return Err(AiError::Forbidden);
        }
        let access = self.access_policy.read_access(principal, &scope).await;
        if access == AiUsageReadAccess::Denied {
            return Err(AiError::Forbidden);
        }
        let (principal_kind, principal_subject) = principal_identity(principal);
        let created_at = match (filter.created_from(), filter.created_to()) {
            (None, None) => None,
            (from, to) => Some(Int64Filter {
                gte: from,
                lt: to,
                ..Default::default()
            }),
        };
        let connection = {
            let filter = AiUsageEntryRecordWhereInput {
                scope_kind: Some(StringFilter {
                    eq: Some(scope.kind),
                    ..Default::default()
                }),
                scope_id: Some(StringFilter {
                    eq: Some(scope.id),
                    ..Default::default()
                }),
                tenant_id: Some(match scope.tenant_id {
                    Some(tenant_id) => StringFilter {
                        eq: Some(tenant_id),
                        ..Default::default()
                    },
                    None => StringFilter {
                        is_null: Some(true),
                        ..Default::default()
                    },
                }),
                principal_kind: (access == AiUsageReadAccess::OwnPrincipal).then(|| StringFilter {
                    eq: Some(principal_kind),
                    ..Default::default()
                }),
                principal_subject: (access == AiUsageReadAccess::OwnPrincipal).then(|| {
                    StringFilter {
                        eq: Some(principal_subject.to_owned()),
                        ..Default::default()
                    }
                }),
                provider_kind: filter.provider_kind().map(|value| StringFilter {
                    eq: Some(value.to_owned()),
                    ..Default::default()
                }),
                provider_model: filter.provider_model().map(|value| StringFilter {
                    eq: Some(value.to_owned()),
                    ..Default::default()
                }),
                created_at,
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                page_input(&page, false),
                move |chunk| {
                    AiUsageEntryRecord::keyset_connection_page(
                        &self.database,
                        filter.clone(),
                        chunk,
                    )
                },
            )
        }
        .await
        .map_err(map_usage)?;
        Ok(AiUsageConnection {
            edges: connection
                .edges
                .into_iter()
                .map(|edge| AiUsageEdge {
                    node: usage_view(edge.node),
                    cursor: edge.cursor,
                })
                .collect(),
            page_info: connection.page_info,
        })
    }
}

fn usage_view(record: AiUsageEntryRecord) -> AiUsageView {
    AiUsageView {
        id: record.id,
        budget_reservation_id: record.budget_reservation_id,
        scope_kind: record.scope_kind,
        scope_id: record.scope_id,
        tenant_id: record.tenant_id,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_id: record.session_id,
        run_id: record.run_id,
        provider_kind: record.provider_kind,
        provider_model: record.provider_model,
        input_tokens: record.input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        output_tokens: record.output_tokens,
        tool_units: record.tool_units,
        image_units: record.image_units,
        cost_microunits: record.cost_microunits,
        created_at: record.created_at,
    }
}

fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    if scope.kind.trim().is_empty()
        || scope.kind.len() > 128
        || scope.id.trim().is_empty()
        || scope.id.len() > 512
        || scope
            .tenant_id
            .as_ref()
            .is_some_and(|tenant| tenant.trim().is_empty() || tenant.len() > 512)
    {
        return Err(AiError::InvalidInput("invalid AI usage scope".to_owned()));
    }
    Ok(())
}

#[cfg(all(test, feature = "sqlite"))]
#[path = "../tests/orm_usage/unit.rs"]
mod tests;
