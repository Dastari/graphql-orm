//! ORM-backed 5-channel usage detail reporting, bounded IANA-timezone rollup
//! queries, and server-verified consent-gated external usage ingestion.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use graphql_orm::graphql::pagination::{KeysetConnectionInput, ValidatedKeysetConnection};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::harness_text::is_control_or_format;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, map_usage, page_input, principal_identity};
use crate::persistence::*;
use crate::usage_rollup::{ComputedTimeBucket, compute_time_bucket};
use crate::{
    AiError, AiExternalUsageIngestionOutcome, AiExternalUsageIngestionRequest,
    AiExternalUsageIngestionService, AiExternalUsageRecordInput, AiHarnessDiscoveryService,
    AiHarnessDriverKind, AiHarnessInstanceId, AiInstalledHarnessView, AiScope, AiUsageAccessPolicy,
    AiUsageDetailConnection, AiUsageDetailEdge, AiUsageDetailFilter, AiUsageDetailView,
    AiUsageReadAccess, AiUsageRecordSource, AiUsageRollupBucketView, AiUsageRollupDimension,
    AiUsageRollupQuery, AiUsageRollupService, AiUsageRollupTotalsView, AiUsageRollupView,
    MAX_AI_EXTERNAL_SESSION_ID_BYTES, MAX_AI_EXTERNAL_USAGE_INGEST_BATCH,
    MAX_AI_USAGE_DEDUPE_KEY_BYTES, MAX_AI_USAGE_TIMESTAMP_SECONDS,
};

const DEFAULT_MAX_ROWS_SCANNED: usize = 50_000;
const HARD_MAX_ROWS_SCANNED: usize = 500_000;
const DEFAULT_SCAN_PAGE_SIZE: i64 = 500;
const HARD_MAX_SCAN_PAGE_SIZE: i64 = 2_000;
const MAXIMUM_MODEL_LENGTH: usize = 200;
const MAXIMUM_INGEST_TRANSACTION_RETRIES: usize = 4;

/// Validated deployment bounds for [`OrmAiUsageRollupService`] scans.
///
/// `max_rows_scanned` bounds the number of **matched** usage rows folded into
/// memory across one rollup query (not raw database rows examined by the
/// storage engine before filter predicates apply). If a query matches more
/// than `max_rows_scanned` rows, the service fails closed with
/// [`AiError::InvalidInput`] rather than returning silently partial totals.
///
/// Note on database indexing: `idx_graphql_orm_ai_usage_entries_created_id`
/// indexes `(created_at DESC, id DESC)` without a scope prefix, so ORM-table
/// rollup and detail queries read rows across scopes inside the requested time
/// window before applying scope/principal filters. Rollup queries always
/// require a bounded `[created_from, created_to)` interval (`<= 366 days`);
/// callers of `usage_details` (`aiUsageDetails`) should likewise supply
/// `created_from`/`created_to` to avoid scanning the full table for sparse
/// scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiUsageRollupLimits {
    max_rows_scanned: usize,
    page_size: i64,
}

impl Default for AiUsageRollupLimits {
    fn default() -> Self {
        Self {
            max_rows_scanned: DEFAULT_MAX_ROWS_SCANNED,
            page_size: DEFAULT_SCAN_PAGE_SIZE,
        }
    }
}

impl AiUsageRollupLimits {
    /// Creates validated rollup scan bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless `max_rows_scanned` is
    /// in `1..=500_000` and `page_size` is in `1..=2_000`.
    pub fn new(max_rows_scanned: usize, page_size: i64) -> Result<Self, AiError> {
        if !(1..=HARD_MAX_ROWS_SCANNED).contains(&max_rows_scanned)
            || !(1..=HARD_MAX_SCAN_PAGE_SIZE).contains(&page_size)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI usage rollup limits".to_owned(),
            ));
        }
        Ok(Self {
            max_rows_scanned,
            page_size,
        })
    }

    /// Maximum total matched rows folded across one rollup query before failing
    /// closed.
    pub const fn max_rows_scanned(self) -> usize {
        self.max_rows_scanned
    }

    /// Keyset batch size used while scanning usage tables.
    pub const fn page_size(self) -> i64 {
        self.page_size
    }
}

/// ORM-backed authenticated usage rollup and 5-channel detail service.
///
/// Enforces [`AiUsageAccessPolicy`] (`Denied`, `OwnPrincipal`, `WholeScope`)
/// and exact tenant boundaries on every request. Under
/// [`AiUsageReadAccess::OwnPrincipal`], queries are restricted to the caller's
/// own rows and `principal_kind`/`principal_subject` are redacted/omitted from
/// every returned rollup bucket.
///
/// Corrupt persisted rows (such as negative token counters or sub-channels
/// exceeding totals) fail closed with [`AiError::InvalidConfiguration`].
#[derive(Clone)]
pub struct OrmAiUsageRollupService {
    database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiUsageAccessPolicy>,
    limits: AiUsageRollupLimits,
}

impl OrmAiUsageRollupService {
    /// Creates a bounded usage rollup and detail service over the AI ORM database.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiUsageAccessPolicy>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            access_policy,
            limits: AiUsageRollupLimits::default(),
        }
    }

    /// Overrides the default scan bounds for rollup queries.
    #[must_use]
    pub const fn with_limits(mut self, limits: AiUsageRollupLimits) -> Self {
        self.limits = limits;
        self
    }

    async fn authorize(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiUsageReadAccess, AiError> {
        validate_scope(scope)?;
        if let Some(tenant_id) = principal.tenant_id()
            && scope.tenant_id.as_deref() != Some(tenant_id)
        {
            return Err(AiError::Forbidden);
        }
        let access = self.access_policy.read_access(principal, scope).await;
        if access == AiUsageReadAccess::Denied {
            return Err(AiError::Forbidden);
        }
        Ok(access)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SessionKey {
    Orm(Uuid),
    External {
        harness_kind: String,
        provider_instance_id: String,
        external_session_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RollupGroupKey {
    time_bucket: Option<ComputedTimeBucket>,
    source: Option<AiUsageRecordSource>,
    provider_kind: Option<String>,
    harness_kind: Option<String>,
    provider_instance_id: Option<String>,
    provider_model: Option<String>,
    principal_kind: Option<String>,
    principal_subject: Option<String>,
}

#[derive(Default)]
struct BucketAccumulator {
    totals: AiUsageRollupTotalsView,
    sessions: BTreeSet<SessionKey>,
}

struct NormalizedUsageRow {
    source: AiUsageRecordSource,
    timestamp: i64,
    provider_kind: String,
    harness_kind: Option<String>,
    provider_instance_id: Option<String>,
    provider_model: String,
    principal_kind: String,
    principal_subject: String,
    session_key: Option<SessionKey>,
    uncached_input_tokens: i64,
    cached_input_tokens: i64,
    cache_write_input_tokens: i64,
    output_tokens: i64,
    reasoning_output_tokens: i64,
    total_tokens: i64,
    tool_units: i64,
    image_units: i64,
    cost_microunits: Option<i64>,
    cache_savings_microunits: Option<i64>,
}

fn add_row_to_totals(
    totals: &mut AiUsageRollupTotalsView,
    row: &NormalizedUsageRow,
) -> Result<(), AiError> {
    let overflow =
        || AiError::InvalidConfiguration("AI usage rollup arithmetic overflow".to_owned());
    totals.uncached_input_tokens = totals
        .uncached_input_tokens
        .checked_add(row.uncached_input_tokens)
        .ok_or_else(overflow)?;
    totals.cached_input_tokens = totals
        .cached_input_tokens
        .checked_add(row.cached_input_tokens)
        .ok_or_else(overflow)?;
    totals.cache_write_input_tokens = totals
        .cache_write_input_tokens
        .checked_add(row.cache_write_input_tokens)
        .ok_or_else(overflow)?;
    totals.output_tokens = totals
        .output_tokens
        .checked_add(row.output_tokens)
        .ok_or_else(overflow)?;
    totals.reasoning_output_tokens = totals
        .reasoning_output_tokens
        .checked_add(row.reasoning_output_tokens)
        .ok_or_else(overflow)?;
    totals.total_tokens = totals
        .total_tokens
        .checked_add(row.total_tokens)
        .ok_or_else(overflow)?;
    totals.tool_units = totals
        .tool_units
        .checked_add(row.tool_units)
        .ok_or_else(overflow)?;
    totals.image_units = totals
        .image_units
        .checked_add(row.image_units)
        .ok_or_else(overflow)?;
    if let Some(cost) = row.cost_microunits {
        totals.cost_microunits = totals
            .cost_microunits
            .checked_add(cost)
            .ok_or_else(overflow)?;
    } else {
        totals.unpriced_record_count = totals
            .unpriced_record_count
            .checked_add(1)
            .ok_or_else(overflow)?;
    }
    if let Some(savings) = row.cache_savings_microunits {
        totals.cache_savings_microunits = totals
            .cache_savings_microunits
            .checked_add(savings)
            .ok_or_else(overflow)?;
    }
    totals.record_count = totals.record_count.checked_add(1).ok_or_else(overflow)?;
    Ok(())
}

#[async_trait]
impl AiUsageRollupService for OrmAiUsageRollupService {
    async fn usage_rollup(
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

        let mut fold_row = |row: NormalizedUsageRow| -> Result<(), AiError> {
            rows_scanned = rows_scanned.saturating_add(1);
            if rows_scanned > self.limits.max_rows_scanned {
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
                    first: Some(self.limits.page_size),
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
                    first: Some(self.limits.page_size),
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

    async fn usage_details(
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

/// ORM-backed external harness usage ingestion service with server-side
/// per-instance consent verification.
///
/// Resolves only the `provider_instance_id`s referenced by each batch against
/// the host's [`AiHarnessDiscoveryService`] via
/// [`AiHarnessDiscoveryService::resolve_harnesses`], requiring that every
/// referenced instance exists in `scope`, is enabled, matches `harness_kind`,
/// and carries live `usage_access == AiHarnessUsageAccess::Allowed`. Filtering
/// isolates unrelated invalid or duplicate *entries* returned by discovery,
/// while hosts whose `list_harnesses` fails as a whole on an unrelated probe
/// must override [`AiHarnessDiscoveryService::resolve_harnesses`] (implemented
/// on the bundled `LocalHarnessControlPlaneHost` in `graphql-orm-ai-harnesses`
/// `0.4.0+`). Enforces owner-principal tenant isolation, live runtime recovery
/// epochs, atomic batch rollback on payload conflict, and per-scope idempotent
/// `(scope_key, dedupe_key)` deduplication (with bounded retries on concurrent
/// duplicate writes).
///
/// # Trust and concurrency boundaries
///
/// - [`AiHarnessDiscoveryService`] is a **fully trusted host boundary**: its
///   returned snapshots are the authoritative server-side consent source.
/// - Consent verification runs **once before the write transaction** opens. A
///   concurrent consent revocation that completes after verification succeeds
///   and before the transaction commits may still allow that in-flight batch
///   to commit (the standard pre-transaction TOCTOU window). Hosts that need
///   strictly serialized revocation must coordinate around ingestion jobs.
#[derive(Clone)]
pub struct OrmAiExternalUsageIngestionService {
    database: Database<AiOrmBackend>,
    harness_discovery: Arc<dyn AiHarnessDiscoveryService>,
}

impl OrmAiExternalUsageIngestionService {
    /// Creates an external usage ingestion service backed by `database` and
    /// verifying per-instance consent against `harness_discovery`.
    pub fn new(
        database: Database<AiOrmBackend>,
        harness_discovery: Arc<dyn AiHarnessDiscoveryService>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            harness_discovery,
        }
    }

    async fn verify_instance_consents(
        &self,
        owner_principal: &AuthPrincipal,
        scope: &AiScope,
        records: &[ValidatedExternalRecord],
    ) -> Result<(), AiError> {
        let mut required_instances: BTreeSet<(&AiHarnessInstanceId, &AiHarnessDriverKind)> =
            BTreeSet::new();
        let mut requested_id_set: BTreeSet<&str> = BTreeSet::new();
        let mut requested_ids: Vec<AiHarnessInstanceId> = Vec::new();
        for record in records {
            required_instances.insert((&record.provider_instance_id, &record.harness_kind));
            if requested_id_set.insert(record.provider_instance_id.as_str()) {
                requested_ids.push(record.provider_instance_id.clone());
            }
        }

        let harnesses = self
            .harness_discovery
            .resolve_harnesses(owner_principal, scope.clone(), &requested_ids)
            .await?;
        let mut by_instance: BTreeMap<String, AiInstalledHarnessView> = BTreeMap::new();
        for harness in harnesses {
            // Ignore any unrelated harness entries returned by a discovery
            // implementation so an unrelated broken or duplicate entry never
            // blocks ingestion for healthy referenced instances.
            if !requested_id_set.contains(harness.instance_id.as_str()) {
                continue;
            }
            harness.validate()?;
            if by_instance
                .insert(harness.instance_id.clone(), harness)
                .is_some()
            {
                return Err(AiError::InvalidConfiguration(
                    "duplicate harness instance returned by discovery service".to_owned(),
                ));
            }
        }

        for (instance_id, harness_kind) in required_instances {
            let Some(harness) = by_instance.get(instance_id.as_str()) else {
                return Err(AiError::Forbidden);
            };
            if !harness.enabled
                || !harness.usage_access.is_allowed()
                || harness.driver_kind != harness_kind.as_str()
            {
                return Err(AiError::Forbidden);
            }
        }
        Ok(())
    }

    #[allow(
        clippy::result_large_err,
        reason = "distinguishes business outcomes from retryable or conflicting ORM transactions"
    )]
    async fn ingest_once(
        &self,
        scope: AiScope,
        scope_key: String,
        principal_kind: String,
        principal_subject: String,
        records: Vec<ValidatedExternalRecord>,
        in_batch_skipped: usize,
    ) -> Result<Result<AiExternalUsageIngestionOutcome, AiError>, TransactionError> {
        let deterministic_conflict = Arc::new(AtomicBool::new(false));
        let conflict_flag = Arc::clone(&deterministic_conflict);
        let outcome = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let _live = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let mut inserted_count: usize = 0;
                    let mut duplicate_skipped_count = in_batch_skipped;

                    for record in records {
                        let existing = tx
                            .query::<AiExternalUsageEntryRecord>()
                            .filter(AiExternalUsageEntryRecordWhereInput {
                                scope_key: Some(StringFilter {
                                    eq: Some(scope_key.clone()),
                                    ..Default::default()
                                }),
                                dedupe_key: Some(StringFilter {
                                    eq: Some(record.dedupe_key.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if let Some(found) = existing.first() {
                            if existing.len() > 1
                                || !record.matches_persisted(
                                    found,
                                    &scope,
                                    &principal_kind,
                                    &principal_subject,
                                )
                            {
                                // Return Err so the transaction rolls back all
                                // earlier inserts in this batch atomically.
                                conflict_flag.store(true, Ordering::Release);
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            duplicate_skipped_count += 1;
                            continue;
                        }

                        tx.insert::<AiExternalUsageEntryRecord>(
                            CreateAiExternalUsageEntryRecordInput {
                                id: Uuid::new_v4(),
                                scope_key: scope_key.clone(),
                                dedupe_key: record.dedupe_key,
                                scope_kind: scope.kind.clone(),
                                scope_id: scope.id.clone(),
                                tenant_id: scope.tenant_id.clone(),
                                principal_kind: principal_kind.clone(),
                                principal_subject: principal_subject.clone(),
                                external_session_id: record.external_session_id,
                                provider_kind: record.provider_kind,
                                harness_kind: record.harness_kind.as_str().to_owned(),
                                provider_instance_id: record
                                    .provider_instance_id
                                    .as_str()
                                    .to_owned(),
                                provider_model: record.provider_model,
                                uncached_input_tokens: record.uncached_input_tokens,
                                cached_input_tokens: record.cached_input_tokens,
                                cache_write_input_tokens: record.cache_write_input_tokens,
                                output_tokens: record.output_tokens,
                                reasoning_output_tokens: record.reasoning_output_tokens,
                                cost_microunits: record.cost_microunits,
                                cache_savings_microunits: record.cache_savings_microunits,
                                recorded_at: record.recorded_at,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        inserted_count += 1;
                    }

                    Ok(AiExternalUsageIngestionOutcome {
                        inserted_count,
                        duplicate_skipped_count,
                    })
                })
            })
            .await;

        match outcome {
            Ok(result) => Ok(Ok(result)),
            Err(_) if deterministic_conflict.load(Ordering::Acquire) => {
                // Transaction already rolled back; do not retry deterministic
                // payload or duplicate-row mismatches.
                Ok(Err(AiError::Conflict))
            }
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ValidatedExternalRecord {
    dedupe_key: String,
    harness_kind: AiHarnessDriverKind,
    provider_instance_id: AiHarnessInstanceId,
    provider_kind: String,
    external_session_id: String,
    provider_model: String,
    recorded_at: i64,
    uncached_input_tokens: i64,
    cached_input_tokens: i64,
    cache_write_input_tokens: i64,
    output_tokens: i64,
    reasoning_output_tokens: i64,
    cost_microunits: Option<i64>,
    cache_savings_microunits: Option<i64>,
}

impl ValidatedExternalRecord {
    fn from_input(input: AiExternalUsageRecordInput) -> Result<Self, AiError> {
        if input.dedupe_key.is_empty()
            || input.dedupe_key.trim() != input.dedupe_key
            || input.dedupe_key.len() > MAX_AI_USAGE_DEDUPE_KEY_BYTES
            || !input.dedupe_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(AiError::InvalidInput(
                "invalid external usage dedupe_key".to_owned(),
            ));
        }
        let external_session_id = input.external_session_id.trim().to_owned();
        if external_session_id.is_empty()
            || external_session_id.len() > MAX_AI_EXTERNAL_SESSION_ID_BYTES
            || external_session_id.chars().any(is_control_or_format)
        {
            return Err(AiError::InvalidInput(
                "invalid external usage session id".to_owned(),
            ));
        }
        let provider_model = input.provider_model.trim().to_owned();
        if provider_model.is_empty()
            || provider_model.len() > MAXIMUM_MODEL_LENGTH
            || provider_model.chars().any(is_control_or_format)
        {
            return Err(AiError::InvalidInput(
                "invalid external usage provider model".to_owned(),
            ));
        }
        if !(0..=MAX_AI_USAGE_TIMESTAMP_SECONDS).contains(&input.recorded_at) {
            return Err(AiError::InvalidInput(
                "invalid external usage recorded_at timestamp".to_owned(),
            ));
        }
        let uncached_input_tokens = to_non_negative_i64(input.uncached_input_tokens)?;
        let cached_input_tokens = to_non_negative_i64(input.cached_input_tokens)?;
        let cache_write_input_tokens = to_non_negative_i64(input.cache_write_input_tokens)?;
        let output_tokens = to_non_negative_i64(input.output_tokens)?;
        let reasoning_output_tokens = to_non_negative_i64(input.reasoning_output_tokens)?;
        let _total = checked_five_channel_sum(
            uncached_input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
        )
        .map_err(|_| AiError::InvalidInput("external usage token sum overflow".to_owned()))?;
        let cost_microunits = input.cost_microunits.map(to_non_negative_i64).transpose()?;
        let cache_savings_microunits = input
            .cache_savings_microunits
            .map(to_non_negative_i64)
            .transpose()?;

        Ok(Self {
            dedupe_key: input.dedupe_key,
            harness_kind: input.harness_kind,
            provider_instance_id: input.provider_instance_id,
            provider_kind: input.provider_kind.as_str().to_owned(),
            external_session_id,
            provider_model,
            recorded_at: input.recorded_at,
            uncached_input_tokens,
            cached_input_tokens,
            cache_write_input_tokens,
            output_tokens,
            reasoning_output_tokens,
            cost_microunits,
            cache_savings_microunits,
        })
    }

    fn matches_persisted(
        &self,
        existing: &AiExternalUsageEntryRecord,
        scope: &AiScope,
        principal_kind: &str,
        principal_subject: &str,
    ) -> bool {
        existing.scope_kind == scope.kind
            && existing.scope_id == scope.id
            && existing.tenant_id == scope.tenant_id
            && existing.principal_kind == principal_kind
            && existing.principal_subject == principal_subject
            && existing.external_session_id == self.external_session_id
            && existing.provider_kind == self.provider_kind
            && existing.harness_kind == self.harness_kind.as_str()
            && existing.provider_instance_id == self.provider_instance_id.as_str()
            && existing.provider_model == self.provider_model
            && existing.uncached_input_tokens == self.uncached_input_tokens
            && existing.cached_input_tokens == self.cached_input_tokens
            && existing.cache_write_input_tokens == self.cache_write_input_tokens
            && existing.output_tokens == self.output_tokens
            && existing.reasoning_output_tokens == self.reasoning_output_tokens
            && existing.cost_microunits == self.cost_microunits
            && existing.cache_savings_microunits == self.cache_savings_microunits
            && existing.recorded_at == self.recorded_at
    }
}

#[async_trait]
impl AiExternalUsageIngestionService for OrmAiExternalUsageIngestionService {
    async fn ingest_external_usage(
        &self,
        request: AiExternalUsageIngestionRequest,
    ) -> Result<AiExternalUsageIngestionOutcome, AiError> {
        validate_scope(&request.scope)?;
        if let Some(tenant_id) = request.owner_principal.tenant_id()
            && request.scope.tenant_id.as_deref() != Some(tenant_id)
        {
            return Err(AiError::Forbidden);
        }
        if request.records.len() > MAX_AI_EXTERNAL_USAGE_INGEST_BATCH {
            return Err(AiError::InvalidInput(
                "external usage ingestion batch exceeds maximum size".to_owned(),
            ));
        }

        let mut in_batch_skipped: usize = 0;
        let mut unique_records: BTreeMap<String, ValidatedExternalRecord> = BTreeMap::new();
        for raw in request.records {
            let validated = ValidatedExternalRecord::from_input(raw)?;
            match unique_records.get(&validated.dedupe_key) {
                Some(existing) if existing == &validated => {
                    in_batch_skipped += 1;
                }
                Some(_) => {
                    return Err(AiError::Conflict);
                }
                None => {
                    unique_records.insert(validated.dedupe_key.clone(), validated);
                }
            }
        }

        if unique_records.is_empty() {
            return Ok(AiExternalUsageIngestionOutcome {
                inserted_count: 0,
                duplicate_skipped_count: in_batch_skipped,
            });
        }

        let records: Vec<ValidatedExternalRecord> = unique_records.into_values().collect();
        self.verify_instance_consents(&request.owner_principal, &request.scope, &records)
            .await?;

        let scope = request.scope;
        let scope_key = crate::ai_scope_key(&scope);
        let (principal_kind, principal_subject) = principal_identity(&request.owner_principal);
        let principal_subject = principal_subject.to_owned();

        for retry in 0..=MAXIMUM_INGEST_TRANSACTION_RETRIES {
            match self
                .ingest_once(
                    scope.clone(),
                    scope_key.clone(),
                    principal_kind.clone(),
                    principal_subject.clone(),
                    records.clone(),
                    in_batch_skipped,
                )
                .await
            {
                Ok(result) => return result,
                Err(TransactionError::Retryable(_))
                    if retry < MAXIMUM_INGEST_TRANSACTION_RETRIES =>
                {
                    tokio::task::yield_now().await;
                }
                Err(TransactionError::Rejected(ref err) | TransactionError::Failed(ref err))
                    if matches!(
                        err.code,
                        OrmErrorCode::ConstraintViolation | OrmErrorCode::Conflict
                    ) && retry < MAXIMUM_INGEST_TRANSACTION_RETRIES =>
                {
                    // A concurrent duplicate batch may have won the unique
                    // `(scope_key, dedupe_key)` insert between our check and
                    // insert (which surfaces as `ConstraintViolation` on
                    // PostgreSQL, MSSQL, and SQLite); retry so exact
                    // duplicates skip idempotently while payload mismatches
                    // still roll back atomically and fail closed with Conflict.
                    // The loop is bounded (`MAXIMUM_INGEST_TRANSACTION_RETRIES = 4`),
                    // so any non-duplicate constraint error also terminates
                    // cleanly after the bounded retries.
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }
}

fn normalize_orm_row(record: AiUsageEntryRecord) -> Result<NormalizedUsageRow, AiError> {
    let (uncached_input_tokens, output_tokens, total_tokens) = validate_orm_channels(&record)?;
    Ok(NormalizedUsageRow {
        source: AiUsageRecordSource::Orm,
        timestamp: record.created_at,
        provider_kind: record.provider_kind,
        harness_kind: record.harness_kind,
        provider_instance_id: record.provider_instance_id,
        provider_model: record.provider_model,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_key: record.session_id.map(SessionKey::Orm),
        uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: record.tool_units,
        image_units: record.image_units,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
    })
}

fn normalize_external_row(
    record: AiExternalUsageEntryRecord,
) -> Result<NormalizedUsageRow, AiError> {
    let total_tokens = validate_external_channels(&record)?;
    let session_key =
        (!record.external_session_id.trim().is_empty()).then(|| SessionKey::External {
            harness_kind: record.harness_kind.clone(),
            provider_instance_id: record.provider_instance_id.clone(),
            external_session_id: record.external_session_id.clone(),
        });
    Ok(NormalizedUsageRow {
        source: AiUsageRecordSource::External,
        timestamp: record.recorded_at,
        provider_kind: record.provider_kind,
        harness_kind: Some(record.harness_kind),
        provider_instance_id: Some(record.provider_instance_id),
        provider_model: record.provider_model,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_key,
        uncached_input_tokens: record.uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens: record.output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: 0,
        image_units: 0,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
    })
}

fn detail_view_from_orm(record: AiUsageEntryRecord) -> Result<AiUsageDetailView, AiError> {
    let (uncached_input_tokens, output_tokens, total_tokens) = validate_orm_channels(&record)?;
    Ok(AiUsageDetailView {
        id: record.id,
        source: AiUsageRecordSource::Orm,
        budget_reservation_id: Some(record.budget_reservation_id),
        dedupe_key: None,
        scope_kind: record.scope_kind,
        scope_id: record.scope_id,
        tenant_id: record.tenant_id,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_id: record.session_id,
        external_session_id: None,
        run_id: record.run_id,
        provider_kind: record.provider_kind,
        harness_kind: record.harness_kind,
        provider_instance_id: record.provider_instance_id,
        provider_model: record.provider_model,
        uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: record.tool_units,
        image_units: record.image_units,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
        created_at: record.created_at,
    })
}

fn detail_view_from_external(
    record: AiExternalUsageEntryRecord,
) -> Result<AiUsageDetailView, AiError> {
    let total_tokens = validate_external_channels(&record)?;
    Ok(AiUsageDetailView {
        id: record.id,
        source: AiUsageRecordSource::External,
        budget_reservation_id: None,
        dedupe_key: Some(record.dedupe_key),
        scope_kind: record.scope_kind,
        scope_id: record.scope_id,
        tenant_id: record.tenant_id,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_id: None,
        external_session_id: Some(record.external_session_id),
        run_id: None,
        provider_kind: record.provider_kind,
        harness_kind: Some(record.harness_kind),
        provider_instance_id: Some(record.provider_instance_id),
        provider_model: record.provider_model,
        uncached_input_tokens: record.uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens: record.output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: 0,
        image_units: 0,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
        created_at: record.recorded_at,
    })
}

fn validate_orm_channels(record: &AiUsageEntryRecord) -> Result<(i64, i64, i64), AiError> {
    if record.input_tokens < 0
        || record.cached_input_tokens < 0
        || record.cache_write_input_tokens < 0
        || record.output_tokens < 0
        || record.reasoning_output_tokens < 0
        || record.tool_units < 0
        || record.image_units < 0
        || record.cost_microunits.is_some_and(|cost| cost < 0)
        || record
            .cache_savings_microunits
            .is_some_and(|savings| savings < 0)
    {
        return Err(AiError::InvalidConfiguration(
            "corrupt negative AI usage ledger record".to_owned(),
        ));
    }
    let input_subchannels = record
        .cached_input_tokens
        .checked_add(record.cache_write_input_tokens)
        .ok_or_else(|| {
            AiError::InvalidConfiguration("corrupt AI usage input sub-channel overflow".to_owned())
        })?;
    let uncached_input = record
        .input_tokens
        .checked_sub(input_subchannels)
        .filter(|value| *value >= 0)
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "corrupt AI usage cached/cache-write tokens exceed total input".to_owned(),
            )
        })?;
    let standard_output = record
        .output_tokens
        .checked_sub(record.reasoning_output_tokens)
        .filter(|value| *value >= 0)
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "corrupt AI usage reasoning tokens exceed total output".to_owned(),
            )
        })?;
    let total_tokens = checked_five_channel_sum(
        uncached_input,
        record.cached_input_tokens,
        record.cache_write_input_tokens,
        standard_output,
        record.reasoning_output_tokens,
    )?;
    Ok((uncached_input, standard_output, total_tokens))
}

fn validate_external_channels(record: &AiExternalUsageEntryRecord) -> Result<i64, AiError> {
    if record.uncached_input_tokens < 0
        || record.cached_input_tokens < 0
        || record.cache_write_input_tokens < 0
        || record.output_tokens < 0
        || record.reasoning_output_tokens < 0
        || record.cost_microunits.is_some_and(|cost| cost < 0)
        || record
            .cache_savings_microunits
            .is_some_and(|savings| savings < 0)
    {
        return Err(AiError::InvalidConfiguration(
            "corrupt negative external AI usage ledger record".to_owned(),
        ));
    }
    checked_five_channel_sum(
        record.uncached_input_tokens,
        record.cached_input_tokens,
        record.cache_write_input_tokens,
        record.output_tokens,
        record.reasoning_output_tokens,
    )
}

fn checked_five_channel_sum(
    uncached_input: i64,
    cached_input: i64,
    cache_write_input: i64,
    output: i64,
    reasoning_output: i64,
) -> Result<i64, AiError> {
    uncached_input
        .checked_add(cached_input)
        .and_then(|value| value.checked_add(cache_write_input))
        .and_then(|value| value.checked_add(output))
        .and_then(|value| value.checked_add(reasoning_output))
        .ok_or_else(|| AiError::InvalidConfiguration("AI usage token sum overflow".to_owned()))
}

fn to_non_negative_i64(value: u64) -> Result<i64, AiError> {
    i64::try_from(value)
        .map_err(|_| AiError::InvalidInput("external usage counter exceeds storage".to_owned()))
}

fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope_no_control_or_format(scope, "invalid AI usage scope")
}
