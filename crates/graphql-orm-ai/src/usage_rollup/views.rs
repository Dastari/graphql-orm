use async_graphql::SimpleObject;
use graphql_orm::graphql::pagination::PageInfo;
use uuid::Uuid;

use super::types::{AiUsageRecordSource, AiUsageTimeBucket};

/// Top-level rollup totals across all matched usage records in the query window.
///
/// The five token channels (`uncached_input_tokens`, `cached_input_tokens`,
/// `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`) are
/// strictly disjoint and sum to `total_tokens`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageRollupTotalsView {
    /// Non-cached, non-cache-write input tokens.
    pub uncached_input_tokens: i64,
    /// Cached input read tokens.
    pub cached_input_tokens: i64,
    /// Cache-creation / cache-write input tokens.
    pub cache_write_input_tokens: i64,
    /// Standard (non-reasoning) output tokens.
    pub output_tokens: i64,
    /// Reasoning / thinking output tokens.
    pub reasoning_output_tokens: i64,
    /// Exact sum across all five disjoint token channels.
    pub total_tokens: i64,
    /// Authoritatively settled tool units.
    pub tool_units: i64,
    /// Authoritatively settled image units.
    pub image_units: i64,
    /// Sum of cost microunits across priced records.
    ///
    /// For ORM rows this reflects authoritatively settled costs; for ingested
    /// external rows this reflects host-reported costs. Use
    /// [`AiUsageSourceFilter::OrmOnly`](super::AiUsageSourceFilter::OrmOnly) or group by
    /// [`AiUsageRollupDimension::Source`](super::AiUsageRollupDimension::Source) to separate them.
    pub cost_microunits: i64,
    /// Sum of cache-savings microunits across records with known cache savings.
    pub cache_savings_microunits: i64,
    /// Total matched usage records.
    pub record_count: i64,
    /// Number of matched usage records without a cost (`cost_microunits == None`).
    pub unpriced_record_count: i64,
}

/// One grouped usage rollup bucket.
#[derive(Clone, Debug, Default, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageRollupBucketView {
    /// Inclusive Unix-second start of the local IANA time bucket, when
    /// `time_bucket` was requested.
    pub bucket_start: Option<i64>,
    /// Exclusive Unix-second end of the local IANA time bucket, when
    /// `time_bucket` was requested.
    pub bucket_end: Option<i64>,
    /// Localized label (`YYYY-MM-DDTHH:MM:SS±HH:MM` for `Hour`, `YYYY-MM-DD`
    /// for `Day`), when `time_bucket` was requested.
    pub bucket_label: Option<String>,
    /// Usage record source when grouped by [`AiUsageRollupDimension::Source`](super::AiUsageRollupDimension::Source).
    pub source: Option<AiUsageRecordSource>,
    /// Provider family when grouped by [`AiUsageRollupDimension::ProviderKind`](super::AiUsageRollupDimension::ProviderKind).
    pub provider_kind: Option<String>,
    /// Harness driver kind when grouped by [`AiUsageRollupDimension::HarnessKind`](super::AiUsageRollupDimension::HarnessKind).
    pub harness_kind: Option<String>,
    /// Isolated harness instance ID when grouped by
    /// [`AiUsageRollupDimension::ProviderInstanceId`](super::AiUsageRollupDimension::ProviderInstanceId).
    pub provider_instance_id: Option<String>,
    /// Exact model identifier when grouped by
    /// [`AiUsageRollupDimension::ProviderModel`](super::AiUsageRollupDimension::ProviderModel).
    pub provider_model: Option<String>,
    /// Owning principal kind when grouped by
    /// [`AiUsageRollupDimension::PrincipalSubject`](super::AiUsageRollupDimension::PrincipalSubject) under
    /// [`crate::AiUsageReadAccess::WholeScope`]. Always `None` under
    /// [`crate::AiUsageReadAccess::OwnPrincipal`].
    pub principal_kind: Option<String>,
    /// Owning principal subject when grouped by
    /// [`AiUsageRollupDimension::PrincipalSubject`](super::AiUsageRollupDimension::PrincipalSubject) under
    /// [`crate::AiUsageReadAccess::WholeScope`]. Always `None` under
    /// [`crate::AiUsageReadAccess::OwnPrincipal`].
    pub principal_subject: Option<String>,
    /// Non-cached, non-cache-write input tokens in this bucket.
    pub uncached_input_tokens: i64,
    /// Cached input read tokens in this bucket.
    pub cached_input_tokens: i64,
    /// Cache-creation / cache-write input tokens in this bucket.
    pub cache_write_input_tokens: i64,
    /// Standard (non-reasoning) output tokens in this bucket.
    pub output_tokens: i64,
    /// Reasoning / thinking output tokens in this bucket.
    pub reasoning_output_tokens: i64,
    /// Exact sum across all five disjoint token channels in this bucket.
    pub total_tokens: i64,
    /// Authoritatively settled tool units in this bucket.
    pub tool_units: i64,
    /// Authoritatively settled image units in this bucket.
    pub image_units: i64,
    /// Sum of cost microunits across priced records in this bucket (ORM
    /// authoritatively settled plus external host-reported when
    /// `source == All`).
    pub cost_microunits: i64,
    /// Sum of cache-savings microunits in this bucket.
    pub cache_savings_microunits: i64,
    /// Number of usage records in this bucket.
    pub record_count: i64,
    /// Number of unpriced records in this bucket.
    pub unpriced_record_count: i64,
    /// Distinct non-null sessions represented in this bucket.
    pub session_count: i64,
}

/// Complete bounded rollup response returned by [`AiUsageRollupService::usage_rollup`](super::AiUsageRollupService::usage_rollup).
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageRollupView {
    /// Inclusive Unix-second lower bound applied to the query.
    pub created_from: i64,
    /// Exclusive Unix-second upper bound applied to the query.
    pub created_to: i64,
    /// Matched IANA timezone identifier applied for time bucketing.
    pub timezone: String,
    /// Time bucketing granularity applied, if any.
    pub time_bucket: Option<AiUsageTimeBucket>,
    /// Deterministically ordered rollup buckets (capped at `max_buckets`).
    pub buckets: Vec<AiUsageRollupBucketView>,
    /// True when more grouped buckets existed than `max_buckets`; `totals` and
    /// `distinct_session_count` still cover every matched row in the window.
    pub buckets_truncated: bool,
    /// Distinct non-null sessions across the entire matched window without
    /// double-counting sessions that span multiple time buckets or models.
    pub distinct_session_count: i64,
    /// Aggregate totals across every matched record in the window.
    pub totals: AiUsageRollupTotalsView,
}

impl AiUsageRollupView {
    /// Creates an empty rollup view for custom [`AiUsageRollupService`](super::AiUsageRollupService)
    /// implementations.
    pub fn empty(
        created_from: i64,
        created_to: i64,
        timezone: impl Into<String>,
        time_bucket: Option<AiUsageTimeBucket>,
    ) -> Self {
        Self {
            created_from,
            created_to,
            timezone: timezone.into(),
            time_bucket,
            buckets: Vec::new(),
            buckets_truncated: false,
            distinct_session_count: 0,
            totals: AiUsageRollupTotalsView::default(),
        }
    }
}

/// One immutable 5-channel usage detail fact (strictly additive companion to
/// [`crate::AiUsageView`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageDetailView {
    /// Usage fact ID.
    pub id: Uuid,
    /// Provenance source (`Orm` or `External`).
    pub source: AiUsageRecordSource,
    /// Budget reservation settled by this fact (`Some` for `Orm`, `None` for `External`).
    pub budget_reservation_id: Option<Uuid>,
    /// Idempotent deduplication key (`Some` for `External`, `None` for `Orm`).
    pub dedupe_key: Option<String>,
    /// Exact scope kind.
    pub scope_kind: String,
    /// Exact scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Exact principal kind responsible for the usage.
    pub principal_kind: String,
    /// Exact principal subject responsible for the usage.
    pub principal_subject: String,
    /// Owning ORM session ID, when applicable.
    pub session_id: Option<Uuid>,
    /// External harness session ID, when ingested from an external harness.
    pub external_session_id: Option<String>,
    /// Owning ORM run ID, when applicable.
    pub run_id: Option<Uuid>,
    /// Stable provider family.
    pub provider_kind: String,
    /// Optional harness driver family.
    pub harness_kind: Option<String>,
    /// Optional isolated harness instance identifier.
    pub provider_instance_id: Option<String>,
    /// Exact provider or logical model.
    pub provider_model: String,
    /// Disjoint uncached input tokens.
    pub uncached_input_tokens: i64,
    /// Disjoint cached input read tokens.
    pub cached_input_tokens: i64,
    /// Disjoint cache-creation / cache-write input tokens.
    pub cache_write_input_tokens: i64,
    /// Disjoint standard (non-reasoning) output tokens.
    pub output_tokens: i64,
    /// Disjoint reasoning / thinking output tokens.
    pub reasoning_output_tokens: i64,
    /// Exact sum across all five disjoint token channels.
    pub total_tokens: i64,
    /// Authoritatively settled tool units.
    pub tool_units: i64,
    /// Authoritatively settled image units.
    pub image_units: i64,
    /// Cost microunits when priced (authoritatively settled for `Orm`,
    /// host-reported for `External`).
    pub cost_microunits: Option<i64>,
    /// Cache savings microunits when priced (derived/settled for `Orm`,
    /// host-reported for `External`).
    pub cache_savings_microunits: Option<i64>,
    /// Event/commit timestamp in Unix seconds.
    pub created_at: i64,
}

impl AiUsageDetailView {
    /// Creates a zeroed detail view with the required identity fields for
    /// custom [`AiUsageRollupService`](super::AiUsageRollupService) implementations.
    pub fn new(id: Uuid, source: AiUsageRecordSource, created_at: i64) -> Self {
        Self {
            id,
            source,
            created_at,
            ..Self::default()
        }
    }
}

/// One keyset edge in [`AiUsageDetailConnection`].
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageDetailEdge {
    /// Immutable 5-channel usage detail fact.
    pub node: AiUsageDetailView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

impl AiUsageDetailEdge {
    /// Creates one detail edge for custom [`AiUsageRollupService`](super::AiUsageRollupService)
    /// implementations.
    pub fn new(node: AiUsageDetailView, cursor: impl Into<String>) -> Self {
        Self {
            node,
            cursor: cursor.into(),
        }
    }
}

/// Bounded keyset connection of 5-channel usage detail facts.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageDetailConnection {
    /// Bounded result edges.
    pub edges: Vec<AiUsageDetailEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
}

impl AiUsageDetailConnection {
    /// Creates a detail connection for custom [`AiUsageRollupService`](super::AiUsageRollupService)
    /// implementations.
    pub fn new(edges: Vec<AiUsageDetailEdge>, page_info: PageInfo) -> Self {
        Self { edges, page_info }
    }
}
