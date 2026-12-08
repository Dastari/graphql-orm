use agql_auth::AuthPrincipal;
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use super::normalization::{detail_view_from_external, detail_view_from_orm};
use super::service::OrmAiUsageRollupService;
use crate::orm_support::{map_usage, page_input, principal_identity};
use crate::persistence::{
    AiExternalUsageEntryRecord, AiExternalUsageEntryRecordWhereInput, AiUsageEntryRecord,
    AiUsageEntryRecordWhereInput,
};
use crate::{
    AiError, AiScope, AiUsageDetailConnection, AiUsageDetailEdge, AiUsageDetailFilter,
    AiUsageReadAccess, AiUsageRecordSource,
};

impl OrmAiUsageRollupService {
    pub(super) async fn execute_usage_details(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        filter: AiUsageDetailFilter,
        page: ValidatedKeysetConnection,
    ) -> Result<AiUsageDetailConnection, AiError> {
        let access = self.authorize(principal, &scope).await?;
        let (principal_kind, principal_subject) = principal_identity(principal);
        let time_filter = match (filter.created_from(), filter.created_to()) {
            (None, None) => None,
            (from, to) => Some(Int64Filter {
                gte: from,
                lt: to,
                ..Default::default()
            }),
        };
        let tenant_filter = Some(match &scope.tenant_id {
            Some(tenant_id) => StringFilter {
                eq: Some(tenant_id.clone()),
                ..Default::default()
            },
            None => StringFilter {
                is_null: Some(true),
                ..Default::default()
            },
        });
        let principal_kind_filter =
            (access == AiUsageReadAccess::OwnPrincipal).then(|| StringFilter {
                eq: Some(principal_kind),
                ..Default::default()
            });
        let principal_subject_filter =
            (access == AiUsageReadAccess::OwnPrincipal).then(|| StringFilter {
                eq: Some(principal_subject.to_owned()),
                ..Default::default()
            });
        let provider_kind_filter = filter.provider_kind().map(|value| StringFilter {
            eq: Some(value.to_owned()),
            ..Default::default()
        });
        let harness_kind_filter = filter.harness_kind().map(|value| StringFilter {
            eq: Some(value.as_str().to_owned()),
            ..Default::default()
        });
        let provider_instance_filter = filter.provider_instance_id().map(|value| StringFilter {
            eq: Some(value.as_str().to_owned()),
            ..Default::default()
        });
        let provider_model_filter = filter.provider_model().map(|value| StringFilter {
            eq: Some(value.to_owned()),
            ..Default::default()
        });

        match filter.source() {
            AiUsageRecordSource::Orm => {
                let where_input = AiUsageEntryRecordWhereInput {
                    scope_kind: Some(StringFilter {
                        eq: Some(scope.kind),
                        ..Default::default()
                    }),
                    scope_id: Some(StringFilter {
                        eq: Some(scope.id),
                        ..Default::default()
                    }),
                    tenant_id: tenant_filter,
                    principal_kind: principal_kind_filter,
                    principal_subject: principal_subject_filter,
                    provider_kind: provider_kind_filter,
                    harness_kind: harness_kind_filter,
                    provider_instance_id: provider_instance_filter,
                    provider_model: provider_model_filter,
                    created_at: time_filter,
                    ..Default::default()
                };
                let connection = crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    page_input(&page, false),
                    move |chunk| {
                        AiUsageEntryRecord::keyset_connection_page(
                            &self.database,
                            where_input.clone(),
                            chunk,
                        )
                    },
                )
                .await
                .map_err(map_usage)?;

                let mut edges = Vec::with_capacity(connection.edges.len());
                for edge in connection.edges {
                    edges.push(AiUsageDetailEdge {
                        node: detail_view_from_orm(edge.node)?,
                        cursor: edge.cursor,
                    });
                }
                Ok(AiUsageDetailConnection {
                    edges,
                    page_info: connection.page_info,
                })
            }
            AiUsageRecordSource::External => {
                let scope_key = crate::ai_scope_key(&scope);
                let where_input = AiExternalUsageEntryRecordWhereInput {
                    scope_key: Some(StringFilter {
                        eq: Some(scope_key),
                        ..Default::default()
                    }),
                    scope_kind: Some(StringFilter {
                        eq: Some(scope.kind),
                        ..Default::default()
                    }),
                    scope_id: Some(StringFilter {
                        eq: Some(scope.id),
                        ..Default::default()
                    }),
                    tenant_id: tenant_filter,
                    principal_kind: principal_kind_filter,
                    principal_subject: principal_subject_filter,
                    provider_kind: provider_kind_filter,
                    harness_kind: harness_kind_filter,
                    provider_instance_id: provider_instance_filter,
                    provider_model: provider_model_filter,
                    recorded_at: time_filter,
                    ..Default::default()
                };
                let connection = crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    page_input(&page, false),
                    move |chunk| {
                        AiExternalUsageEntryRecord::keyset_connection_page(
                            &self.database,
                            where_input.clone(),
                            chunk,
                        )
                    },
                )
                .await
                .map_err(map_usage)?;

                let mut edges = Vec::with_capacity(connection.edges.len());
                for edge in connection.edges {
                    edges.push(AiUsageDetailEdge {
                        node: detail_view_from_external(edge.node)?,
                        cursor: edge.cursor,
                    });
                }
                Ok(AiUsageDetailConnection {
                    edges,
                    page_info: connection.page_info,
                })
            }
        }
    }
}
