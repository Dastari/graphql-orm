use std::collections::{BTreeMap, BTreeSet};

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::aggregation::{
    BucketAccumulator, NormalizedUsageRow, RollupGroupKey, SessionKey, add_row_to_totals,
};
use super::normalization::{normalize_external_row, normalize_orm_row};
use super::service::OrmAiUsageRollupService;
use crate::orm_support::{map_usage, principal_identity};
use crate::persistence::{
    AiExternalUsageEntryRecord, AiExternalUsageEntryRecordWhereInput, AiUsageEntryRecord,
    AiUsageEntryRecordWhereInput,
};
use crate::usage_rollup::compute_time_bucket;
use crate::{
    AiError, AiScope, AiUsageReadAccess, AiUsageRollupBucketView, AiUsageRollupDimension,
    AiUsageRollupQuery, AiUsageRollupTotalsView, AiUsageRollupView,
};

impl OrmAiUsageRollupService {
    pub(super) async fn execute_usage_rollup(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        query: AiUsageRollupQuery,
    ) -> Result<AiUsageRollupView, AiError> {
        let access = self.authorize(principal, &scope).await?;
        let (caller_kind, caller_subject) = principal_identity(principal);
        if access == AiUsageReadAccess::OwnPrincipal
            && query
                .principal_subject()
                .is_some_and(|subject| subject != caller_subject)
        {
            return Err(AiError::Forbidden);
        }

        let (principal_kind_filter, principal_subject_filter) = match access {
            AiUsageReadAccess::OwnPrincipal => (
                Some(StringFilter {
                    eq: Some(caller_kind),
                    ..Default::default()
                }),
                Some(StringFilter {
                    eq: Some(caller_subject.to_owned()),
                    ..Default::default()
                }),
            ),
            AiUsageReadAccess::WholeScope => (
                None,
                query.principal_subject().map(|value| StringFilter {
                    eq: Some(value.to_owned()),
                    ..Default::default()
                }),
            ),
            AiUsageReadAccess::Denied => return Err(AiError::Forbidden),
        };

        let time_filter = Some(Int64Filter {
            gte: Some(query.created_from()),
            lt: Some(query.created_to()),
            ..Default::default()
        });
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
        let provider_kind_filter = query.provider_kind().map(|value| StringFilter {
            eq: Some(value.to_owned()),
            ..Default::default()
        });
        let harness_kind_filter = query.harness_kind().map(|value| StringFilter {
            eq: Some(value.as_str().to_owned()),
            ..Default::default()
        });
        let provider_instance_filter = query.provider_instance_id().map(|value| StringFilter {
            eq: Some(value.as_str().to_owned()),
            ..Default::default()
        });
        let provider_model_filter = query.provider_model().map(|value| StringFilter {
            eq: Some(value.to_owned()),
            ..Default::default()
        });

        let mut rows_scanned: usize = 0;
        let mut buckets: BTreeMap<RollupGroupKey, BucketAccumulator> = BTreeMap::new();
        let mut totals = AiUsageRollupTotalsView::default();
        let mut distinct_sessions: BTreeSet<SessionKey> = BTreeSet::new();

        let group_by = query.group_by();
        let project_source = group_by.contains(&AiUsageRollupDimension::Source);
        let project_provider_kind = group_by.contains(&AiUsageRollupDimension::ProviderKind);
        let project_harness_kind = group_by.contains(&AiUsageRollupDimension::HarnessKind);
        let project_provider_instance =
            group_by.contains(&AiUsageRollupDimension::ProviderInstanceId);
        let project_provider_model = group_by.contains(&AiUsageRollupDimension::ProviderModel);
        // Principal identity is redacted/omitted under OwnPrincipal even if requested.
        let project_principal = access == AiUsageReadAccess::WholeScope
            && group_by.contains(&AiUsageRollupDimension::PrincipalSubject);

        let max_rows_scanned = self.limits.max_rows_scanned();
        let page_size = self.limits.page_size();

        let mut fold_row = |row: NormalizedUsageRow| -> Result<(), AiError> {
            rows_scanned = rows_scanned.saturating_add(1);
            if rows_scanned > max_rows_scanned {
                return Err(AiError::InvalidInput(
                    "AI usage rollup exceeded maximum scanned row limit; narrow the time range or filters"
                        .to_owned(),
                ));
            }
            let time_bucket = match query.time_bucket() {
                Some(granularity) => Some(compute_time_bucket(
                    row.timestamp,
                    granularity,
                    query.timezone(),
                )?),
                None => None,
            };
            add_row_to_totals(&mut totals, &row)?;
            if let Some(session_key) = row.session_key.clone() {
                distinct_sessions.insert(session_key);
            }
            let key = RollupGroupKey {
                time_bucket,
                source: project_source.then_some(row.source),
                provider_kind: project_provider_kind.then(|| row.provider_kind.clone()),
                harness_kind: if project_harness_kind {
                    row.harness_kind.clone()
                } else {
                    None
                },
                provider_instance_id: if project_provider_instance {
                    row.provider_instance_id.clone()
                } else {
                    None
                },
                provider_model: project_provider_model.then(|| row.provider_model.clone()),
                principal_kind: project_principal.then(|| row.principal_kind.clone()),
                principal_subject: project_principal.then(|| row.principal_subject.clone()),
            };
            let entry = buckets.entry(key).or_default();
            add_row_to_totals(&mut entry.totals, &row)?;
            if let Some(session_key) = row.session_key {
                entry.sessions.insert(session_key);
            }
            Ok(())
        };

        if query.source().includes_orm() {
            let filter = AiUsageEntryRecordWhereInput {
                scope_kind: Some(StringFilter {
                    eq: Some(scope.kind.clone()),
                    ..Default::default()
                }),
                scope_id: Some(StringFilter {
                    eq: Some(scope.id.clone()),
                    ..Default::default()
                }),
                tenant_id: tenant_filter.clone(),
                principal_kind: principal_kind_filter.clone(),
                principal_subject: principal_subject_filter.clone(),
                provider_kind: provider_kind_filter.clone(),
                harness_kind: harness_kind_filter.clone(),
                provider_instance_id: provider_instance_filter.clone(),
                provider_model: provider_model_filter.clone(),
                created_at: time_filter.clone(),
                ..Default::default()
            };
            let mut cursor: Option<String> = None;
            loop {
                let page_request = KeysetConnectionInput {
                    first: Some(page_size),
                    after: cursor.clone(),
                    ..Default::default()
                };
                let page = crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    page_request,
                    {
                        let database = self.database.clone();
                        let filter = filter.clone();
                        move |chunk| {
                            let database = database.clone();
                            let filter = filter.clone();
                            async move {
                                AiUsageEntryRecord::keyset_connection_page(&database, filter, chunk)
                                    .await
                            }
                        }
                    },
                )
                .await
                .map_err(map_usage)?;

                let page_empty = page.edges.is_empty();
                for edge in page.edges {
                    let normalized = normalize_orm_row(edge.node)?;
                    fold_row(normalized)?;
                }
                if !page.page_info.has_next_page || page_empty {
                    break;
                }
                cursor = page.page_info.end_cursor;
                if cursor.is_none() {
                    break;
                }
            }
        }

        if query.source().includes_external() {
            let scope_key = crate::ai_scope_key(&scope);
            let filter = AiExternalUsageEntryRecordWhereInput {
                scope_key: Some(StringFilter {
                    eq: Some(scope_key),
                    ..Default::default()
                }),
                scope_kind: Some(StringFilter {
                    eq: Some(scope.kind.clone()),
                    ..Default::default()
                }),
                scope_id: Some(StringFilter {
                    eq: Some(scope.id.clone()),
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
            let mut cursor: Option<String> = None;
            loop {
                let page_request = KeysetConnectionInput {
                    first: Some(page_size),
                    after: cursor.clone(),
                    ..Default::default()
                };
                let page = crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    page_request,
                    {
                        let database = self.database.clone();
                        let filter = filter.clone();
                        move |chunk| {
                            let database = database.clone();
                            let filter = filter.clone();
                            async move {
                                AiExternalUsageEntryRecord::keyset_connection_page(
                                    &database, filter, chunk,
                                )
                                .await
                            }
                        }
                    },
                )
                .await
                .map_err(map_usage)?;

                let page_empty = page.edges.is_empty();
                for edge in page.edges {
                    let normalized = normalize_external_row(edge.node)?;
                    fold_row(normalized)?;
                }
                if !page.page_info.has_next_page || page_empty {
                    break;
                }
                cursor = page.page_info.end_cursor;
                if cursor.is_none() {
                    break;
                }
            }
        }

        let buckets_truncated = buckets.len() > query.max_buckets();
        let mut bucket_views = Vec::with_capacity(buckets.len().min(query.max_buckets()));
        for (key, acc) in buckets.into_iter().take(query.max_buckets()) {
            let session_count = i64::try_from(acc.sessions.len()).map_err(|_| {
                AiError::InvalidConfiguration("AI usage rollup session count overflow".to_owned())
            })?;
            let (bucket_start, bucket_end, bucket_label) = match key.time_bucket {
                Some(bucket) => (Some(bucket.start), Some(bucket.end), Some(bucket.label)),
                None => (None, None, None),
            };
            bucket_views.push(AiUsageRollupBucketView {
                bucket_start,
                bucket_end,
                bucket_label,
                source: key.source,
                provider_kind: key.provider_kind,
                harness_kind: key.harness_kind,
                provider_instance_id: key.provider_instance_id,
                provider_model: key.provider_model,
                principal_kind: key.principal_kind,
                principal_subject: key.principal_subject,
                uncached_input_tokens: acc.totals.uncached_input_tokens,
                cached_input_tokens: acc.totals.cached_input_tokens,
                cache_write_input_tokens: acc.totals.cache_write_input_tokens,
                output_tokens: acc.totals.output_tokens,
                reasoning_output_tokens: acc.totals.reasoning_output_tokens,
                total_tokens: acc.totals.total_tokens,
                tool_units: acc.totals.tool_units,
                image_units: acc.totals.image_units,
                cost_microunits: acc.totals.cost_microunits,
                cache_savings_microunits: acc.totals.cache_savings_microunits,
                record_count: acc.totals.record_count,
                unpriced_record_count: acc.totals.unpriced_record_count,
                session_count,
            });
        }

        let distinct_session_count = i64::try_from(distinct_sessions.len()).map_err(|_| {
            AiError::InvalidConfiguration("AI usage rollup session count overflow".to_owned())
        })?;

        Ok(AiUsageRollupView {
            created_from: query.created_from(),
            created_to: query.created_to(),
            timezone: query.timezone_name().to_owned(),
            time_bucket: query.time_bucket(),
            buckets: bucket_views,
            buckets_truncated,
            distinct_session_count,
            totals,
        })
    }
}
