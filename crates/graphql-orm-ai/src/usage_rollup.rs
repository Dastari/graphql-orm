//! Authenticated 5-channel usage detail reporting, bounded IANA-timezone
//! rollup queries, and consent-gated external usage ingestion contracts
//! (ADR-0016 Phase 2).
//!
//! This module extends `graphql-orm-ai`'s usage reporting surface strictly
//! additively while leaving [`crate::AiUsageView`] and
//! [`crate::AiUsageService`] unchanged:
//!
//! - [`AiUsageRollupService`] and [`AiUsageRollupQueryRoot`] expose bounded
//!   time-window (`<= 366 days`) rollups (`aiUsageRollup`) and 5-channel
//!   usage detail pages (`aiUsageDetails`) under [`crate::AiUsageAccessPolicy`];
//! - [`AiExternalUsageIngestionService`] defines an opt-in, server-verified
//!   consent-gated ingestion contract using scope-isolated idempotent
//!   `dedupe_key`s and explicit owner-principal attribution;
//! - All 5 token channels (`uncached_input_tokens`, `cached_input_tokens`,
//!   `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`)
//!   are strictly disjoint so their sum equals `total_tokens` with zero
//!   double-counting.

use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use agql_auth::AuthPrincipal;
use async_graphql::{Context, Enum, ErrorExtensions, InputObject, Object, SimpleObject};
use async_trait::async_trait;
use graphql_orm::graphql::pagination::{
    KeysetConnectionInput, PageInfo, ValidatedKeysetConnection,
};
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::{TimeZone, TimeZoneDatabase};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::harness_text::is_control_or_format;
use crate::{
    AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiProviderKindInput, AiScope, AiScopeInput,
    ProviderKind,
};

/// Maximum usage rollup interval accepted by one query (366 days in seconds).
pub const MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS: i64 = 366 * 24 * 60 * 60;
/// Default maximum grouped buckets returned by one rollup query.
pub const DEFAULT_AI_USAGE_ROLLUP_BUCKETS: usize = 500;
/// Hard ceiling on grouped buckets returned by one rollup query.
pub const MAX_AI_USAGE_ROLLUP_BUCKETS: usize = 2_000;
/// Maximum number of external usage records accepted in one ingestion batch.
pub const MAX_AI_EXTERNAL_USAGE_INGEST_BATCH: usize = 1_000;
/// Maximum UTF-8 byte length for a deduplication key.
pub const MAX_AI_USAGE_DEDUPE_KEY_BYTES: usize = 128;
/// Maximum UTF-8 byte length for an external session identifier.
pub const MAX_AI_EXTERNAL_SESSION_ID_BYTES: usize = 256;
/// Maximum UTF-8 byte length for an IANA timezone identifier.
pub const MAX_AI_USAGE_TIMEZONE_BYTES: usize = 64;
/// Maximum supported Unix timestamp (9999-12-31T23:59:59Z) for rollup queries
/// and external usage timestamps.
pub const MAX_AI_USAGE_TIMESTAMP_SECONDS: i64 = 253_402_300_799;

const MAXIMUM_MODEL_LENGTH: usize = 200;
const MAXIMUM_SUBJECT_LENGTH: usize = 512;

static BUNDLED_TZDB: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

/// Provenance source of one usage fact.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Enum,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiUsageRecordSource {
    /// Authoritative provider usage committed through `graphql-orm-ai` budget
    /// reconciliation.
    #[default]
    Orm,
    /// Consent-gated external CLI/harness usage ingested via
    /// [`AiExternalUsageIngestionService`].
    External,
}

/// Source filter applied to a usage rollup query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiUsageSourceFilter {
    /// Include both ORM-managed and ingested external usage records.
    ///
    /// Note that ORM rows carry authoritatively settled costs while external
    /// rows carry host-reported costs; use [`Self::OrmOnly`] or group by
    /// [`AiUsageRollupDimension::Source`] when separating them.
    #[default]
    All,
    /// Include only ORM-managed usage records.
    OrmOnly,
    /// Include only ingested external usage records.
    ExternalOnly,
}

impl AiUsageSourceFilter {
    /// Returns whether ORM-managed usage rows are included.
    pub const fn includes_orm(self) -> bool {
        matches!(self, Self::All | Self::OrmOnly)
    }

    /// Returns whether ingested external usage rows are included.
    pub const fn includes_external(self) -> bool {
        matches!(self, Self::All | Self::ExternalOnly)
    }
}

/// Time-bucketing granularity evaluated in the query's IANA timezone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiUsageTimeBucket {
    /// Group records by local IANA timezone hour (preserving distinct UTC
    /// offsets across DST fall-back transitions).
    Hour,
    /// Group records by local IANA timezone calendar day (accounting for
    /// 23-hour and 25-hour DST days).
    Day,
}

/// Non-time grouping dimension supported by [`AiUsageRollupService::usage_rollup`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Enum,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiUsageRollupDimension {
    /// Group by usage record source (`Orm` vs. `External`).
    Source,
    /// Group by stable provider family.
    ProviderKind,
    /// Group by harness driver family (when recorded).
    HarnessKind,
    /// Group by isolated harness instance identifier (when recorded).
    ProviderInstanceId,
    /// Group by exact provider/logical model identifier.
    ProviderModel,
    /// Group by owning principal subject.
    ///
    /// Under [`crate::AiUsageReadAccess::OwnPrincipal`], principal identity is
    /// redacted/omitted from returned buckets even when requested.
    PrincipalSubject,
}

/// GraphQL input for a bounded usage rollup query.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageRollupQueryInput {
    /// Inclusive Unix-second lower bound (`>= 0`).
    pub created_from: i64,
    /// Exclusive Unix-second upper bound (`created_from < created_to`, span
    /// `<= 366 days`).
    pub created_to: i64,
    /// Optional hour or day time bucketing.
    pub time_bucket: Option<AiUsageTimeBucket>,
    /// IANA timezone identifier present in the bundled IANA timezone database
    /// (for example `"UTC"`, `"America/New_York"`, `"Australia/Sydney"`,
    /// including standard IANA aliases/links such as `"US/Eastern"` and
    /// `"Etc/GMT+5"`). Defaults to `"UTC"`. Raw numeric offset strings such as
    /// `"+05:00"` or `"-04:00"` are rejected.
    ///
    /// Bundled tzdb rules come from `jiff-tzdb` (workspace lockfile: IANA tzdb
    /// `2026f` via `jiff-tzdb 0.1.10`); downstream consumers govern the exact
    /// tzdb release through their own `Cargo.lock`.
    pub timezone: Option<String>,
    /// Optional grouping dimensions in addition to `time_bucket`.
    pub group_by: Option<Vec<AiUsageRollupDimension>>,
    /// Optional exact provider family filter.
    pub provider_kind: Option<AiProviderKindInput>,
    /// Optional exact harness driver kind filter.
    pub harness_kind: Option<String>,
    /// Optional exact harness instance identifier filter.
    pub provider_instance_id: Option<String>,
    /// Optional exact provider model filter.
    pub provider_model: Option<String>,
    /// Optional exact principal subject filter. Under
    /// [`crate::AiUsageReadAccess::OwnPrincipal`], requesting a different
    /// principal's subject fails closed with [`AiError::Forbidden`].
    pub principal_subject: Option<String>,
    /// Optional source filter; defaults to [`AiUsageSourceFilter::All`].
    pub source: Option<AiUsageSourceFilter>,
    /// Optional maximum grouped buckets returned (`1..=2000`, default `500`).
    pub max_buckets: Option<i64>,
}

impl AiUsageRollupQueryInput {
    /// Creates a bounded rollup query input over `[created_from, created_to)`.
    pub const fn new(created_from: i64, created_to: i64) -> Self {
        Self {
            created_from,
            created_to,
            time_bucket: None,
            timezone: None,
            group_by: None,
            provider_kind: None,
            harness_kind: None,
            provider_instance_id: None,
            provider_model: None,
            principal_subject: None,
            source: None,
            max_buckets: None,
        }
    }

    /// Sets the hour or day time-bucketing granularity.
    #[must_use]
    pub const fn with_time_bucket(mut self, time_bucket: AiUsageTimeBucket) -> Self {
        self.time_bucket = Some(time_bucket);
        self
    }

    /// Sets the IANA timezone identifier for time bucketing.
    #[must_use]
    pub fn with_timezone(mut self, timezone: impl Into<String>) -> Self {
        self.timezone = Some(timezone.into());
        self
    }

    /// Sets additional non-time grouping dimensions.
    #[must_use]
    pub fn with_group_by(mut self, group_by: Vec<AiUsageRollupDimension>) -> Self {
        self.group_by = Some(group_by);
        self
    }

    /// Restricts results to one exact provider family.
    #[must_use]
    pub const fn with_provider_kind(mut self, provider_kind: AiProviderKindInput) -> Self {
        self.provider_kind = Some(provider_kind);
        self
    }

    /// Restricts results to one exact harness driver family.
    #[must_use]
    pub fn with_harness_kind(mut self, harness_kind: impl Into<String>) -> Self {
        self.harness_kind = Some(harness_kind.into());
        self
    }

    /// Restricts results to one exact harness instance identifier.
    #[must_use]
    pub fn with_provider_instance_id(mut self, provider_instance_id: impl Into<String>) -> Self {
        self.provider_instance_id = Some(provider_instance_id.into());
        self
    }

    /// Restricts results to one exact provider or logical model.
    #[must_use]
    pub fn with_provider_model(mut self, provider_model: impl Into<String>) -> Self {
        self.provider_model = Some(provider_model.into());
        self
    }

    /// Restricts results to one exact principal subject (subject to
    /// [`crate::AiUsageAccessPolicy`]).
    #[must_use]
    pub fn with_principal_subject(mut self, principal_subject: impl Into<String>) -> Self {
        self.principal_subject = Some(principal_subject.into());
        self
    }

    /// Selects whether to include `All`, `OrmOnly`, or `ExternalOnly` records.
    #[must_use]
    pub const fn with_source(mut self, source: AiUsageSourceFilter) -> Self {
        self.source = Some(source);
        self
    }

    /// Sets the maximum grouped buckets returned (`1..=2000`).
    #[must_use]
    pub const fn with_max_buckets(mut self, max_buckets: i64) -> Self {
        self.max_buckets = Some(max_buckets);
        self
    }
}

/// Validated bounded rollup query passed to [`AiUsageRollupService`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiUsageRollupQuery {
    created_from: i64,
    created_to: i64,
    time_bucket: Option<AiUsageTimeBucket>,
    timezone: TimeZone,
    timezone_name: String,
    group_by: BTreeSet<AiUsageRollupDimension>,
    provider_kind: Option<String>,
    harness_kind: Option<AiHarnessDriverKind>,
    provider_instance_id: Option<AiHarnessInstanceId>,
    provider_model: Option<String>,
    principal_subject: Option<String>,
    source: AiUsageSourceFilter,
    max_buckets: usize,
}

impl AiUsageRollupQuery {
    /// Validates raw rollup query inputs.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for negative/inverted timestamps,
    /// intervals exceeding 366 days, non-IANA or unknown timezone names,
    /// duplicate/invalid grouping dimensions, malformed filters, or out-of-range
    /// bucket caps.
    pub fn validate(input: AiUsageRollupQueryInput) -> Result<Self, AiError> {
        if input.created_from < 0
            || input.created_to < 0
            || input.created_from >= input.created_to
            || input.created_to > MAX_AI_USAGE_TIMESTAMP_SECONDS
            || input.created_to.saturating_sub(input.created_from)
                > MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS
            || Timestamp::from_second(input.created_from).is_err()
            || Timestamp::from_second(input.created_to).is_err()
        {
            return Err(AiError::InvalidInput(
                "invalid AI usage rollup time interval".to_owned(),
            ));
        }

        let (timezone, timezone_name) = match input.timezone {
            None => (TimeZone::UTC, "UTC".to_owned()),
            Some(raw) => parse_iana_timezone(&raw)?,
        };

        let mut group_by = BTreeSet::new();
        if let Some(dimensions) = input.group_by {
            if dimensions.len() > 6 {
                return Err(AiError::InvalidInput(
                    "too many AI usage rollup grouping dimensions".to_owned(),
                ));
            }
            for dimension in dimensions {
                if !group_by.insert(dimension) {
                    return Err(AiError::InvalidInput(
                        "duplicate AI usage rollup grouping dimension".to_owned(),
                    ));
                }
            }
        }

        let harness_kind = input
            .harness_kind
            .map(AiHarnessDriverKind::new)
            .transpose()?;
        let provider_instance_id = input
            .provider_instance_id
            .map(AiHarnessInstanceId::new)
            .transpose()?;
        let provider_model = normalize_optional_filter(
            input.provider_model,
            MAXIMUM_MODEL_LENGTH,
            "provider_model",
        )?;
        let principal_subject = normalize_optional_filter(
            input.principal_subject,
            MAXIMUM_SUBJECT_LENGTH,
            "principal_subject",
        )?;

        let max_buckets = match input.max_buckets {
            None => DEFAULT_AI_USAGE_ROLLUP_BUCKETS,
            Some(value) => {
                let parsed = usize::try_from(value).map_err(|_| {
                    AiError::InvalidInput("invalid AI usage rollup max_buckets".to_owned())
                })?;
                if !(1..=MAX_AI_USAGE_ROLLUP_BUCKETS).contains(&parsed) {
                    return Err(AiError::InvalidInput(
                        "AI usage rollup max_buckets out of bounds".to_owned(),
                    ));
                }
                parsed
            }
        };

        Ok(Self {
            created_from: input.created_from,
            created_to: input.created_to,
            time_bucket: input.time_bucket,
            timezone,
            timezone_name,
            group_by,
            provider_kind: input.provider_kind.map(|kind| kind.as_str().to_owned()),
            harness_kind,
            provider_instance_id,
            provider_model,
            principal_subject,
            source: input.source.unwrap_or_default(),
            max_buckets,
        })
    }

    /// Inclusive Unix-second lower bound.
    pub const fn created_from(&self) -> i64 {
        self.created_from
    }

    /// Exclusive Unix-second upper bound.
    pub const fn created_to(&self) -> i64 {
        self.created_to
    }

    /// Optional hour or day bucketing granularity.
    pub const fn time_bucket(&self) -> Option<AiUsageTimeBucket> {
        self.time_bucket
    }

    /// Matched IANA timezone identifier from the bundled IANA timezone database.
    pub fn timezone_name(&self) -> &str {
        &self.timezone_name
    }

    pub(crate) fn timezone(&self) -> &TimeZone {
        &self.timezone
    }

    /// Validated grouping dimensions.
    pub fn group_by(&self) -> &BTreeSet<AiUsageRollupDimension> {
        &self.group_by
    }

    /// Optional exact provider kind filter.
    pub fn provider_kind(&self) -> Option<&str> {
        self.provider_kind.as_deref()
    }

    /// Optional exact harness driver kind filter.
    pub fn harness_kind(&self) -> Option<&AiHarnessDriverKind> {
        self.harness_kind.as_ref()
    }

    /// Optional exact harness instance identifier filter.
    pub fn provider_instance_id(&self) -> Option<&AiHarnessInstanceId> {
        self.provider_instance_id.as_ref()
    }

    /// Optional exact provider model filter.
    pub fn provider_model(&self) -> Option<&str> {
        self.provider_model.as_deref()
    }

    /// Optional exact principal subject filter.
    pub fn principal_subject(&self) -> Option<&str> {
        self.principal_subject.as_deref()
    }

    /// Source filter (`All`, `OrmOnly`, or `ExternalOnly`).
    pub const fn source(&self) -> AiUsageSourceFilter {
        self.source
    }

    /// Validated maximum grouped buckets to return.
    pub const fn max_buckets(&self) -> usize {
        self.max_buckets
    }
}

impl TryFrom<AiUsageRollupQueryInput> for AiUsageRollupQuery {
    type Error = AiError;

    fn try_from(value: AiUsageRollupQueryInput) -> Result<Self, Self::Error> {
        Self::validate(value)
    }
}

/// Optional bounded filters for 5-channel usage detail pages.
#[derive(Clone, Debug, Default, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[non_exhaustive]
pub struct AiUsageDetailFilterInput {
    /// Usage source to page through; defaults to [`AiUsageRecordSource::Orm`].
    pub source: Option<AiUsageRecordSource>,
    /// Exact provider family.
    pub provider_kind: Option<AiProviderKindInput>,
    /// Exact harness driver kind.
    pub harness_kind: Option<String>,
    /// Exact harness instance identifier.
    pub provider_instance_id: Option<String>,
    /// Exact provider model/logical model.
    pub provider_model: Option<String>,
    /// Inclusive Unix-second lower bound. Supply both time bounds together.
    pub created_from: Option<i64>,
    /// Exclusive Unix-second upper bound. Supply both time bounds together.
    pub created_to: Option<i64>,
}

impl AiUsageDetailFilterInput {
    /// Creates an empty usage detail filter defaulting to ORM-managed rows.
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the usage source (`Orm` or `External`) to page through.
    #[must_use]
    pub const fn with_source(mut self, source: AiUsageRecordSource) -> Self {
        self.source = Some(source);
        self
    }

    /// Restricts results to one exact provider family.
    #[must_use]
    pub const fn with_provider_kind(mut self, provider_kind: AiProviderKindInput) -> Self {
        self.provider_kind = Some(provider_kind);
        self
    }

    /// Restricts results to one exact harness driver family.
    #[must_use]
    pub fn with_harness_kind(mut self, harness_kind: impl Into<String>) -> Self {
        self.harness_kind = Some(harness_kind.into());
        self
    }

    /// Restricts results to one exact harness instance identifier.
    #[must_use]
    pub fn with_provider_instance_id(mut self, provider_instance_id: impl Into<String>) -> Self {
        self.provider_instance_id = Some(provider_instance_id.into());
        self
    }

    /// Restricts results to one exact provider or logical model.
    #[must_use]
    pub fn with_provider_model(mut self, provider_model: impl Into<String>) -> Self {
        self.provider_model = Some(provider_model.into());
        self
    }

    /// Restricts results to the half-open Unix-second interval
    /// `[created_from, created_to)`.
    #[must_use]
    pub const fn with_created_range(mut self, created_from: i64, created_to: i64) -> Self {
        self.created_from = Some(created_from);
        self.created_to = Some(created_to);
        self
    }
}

/// Validated 5-channel usage detail filter passed to [`AiUsageRollupService`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiUsageDetailFilter {
    source: AiUsageRecordSource,
    provider_kind: Option<String>,
    harness_kind: Option<AiHarnessDriverKind>,
    provider_instance_id: Option<AiHarnessInstanceId>,
    provider_model: Option<String>,
    created_from: Option<i64>,
    created_to: Option<i64>,
}

impl AiUsageDetailFilter {
    /// Validates raw usage detail filters.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed identifiers, half-open
    /// time bounds supplied individually, inverted bounds, or intervals above
    /// 366 days.
    pub fn validate(input: AiUsageDetailFilterInput) -> Result<Self, AiError> {
        if input.created_from.is_some_and(|value| value < 0)
            || input
                .created_to
                .is_some_and(|value| !(0..=MAX_AI_USAGE_TIMESTAMP_SECONDS).contains(&value))
            || input.created_from.is_some() != input.created_to.is_some()
            || matches!((input.created_from, input.created_to), (Some(from), Some(to))
                if from >= to || to.saturating_sub(from) > MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS)
        {
            return Err(AiError::InvalidInput(
                "invalid AI usage detail time filter".to_owned(),
            ));
        }

        let harness_kind = input
            .harness_kind
            .map(AiHarnessDriverKind::new)
            .transpose()?;
        let provider_instance_id = input
            .provider_instance_id
            .map(AiHarnessInstanceId::new)
            .transpose()?;
        let provider_model = normalize_optional_filter(
            input.provider_model,
            MAXIMUM_MODEL_LENGTH,
            "provider_model",
        )?;

        Ok(Self {
            source: input.source.unwrap_or_default(),
            provider_kind: input.provider_kind.map(|kind| kind.as_str().to_owned()),
            harness_kind,
            provider_instance_id,
            provider_model,
            created_from: input.created_from,
            created_to: input.created_to,
        })
    }

    /// Usage source (`Orm` or `External`).
    pub const fn source(&self) -> AiUsageRecordSource {
        self.source
    }

    /// Optional exact provider kind filter.
    pub fn provider_kind(&self) -> Option<&str> {
        self.provider_kind.as_deref()
    }

    /// Optional exact harness driver kind filter.
    pub fn harness_kind(&self) -> Option<&AiHarnessDriverKind> {
        self.harness_kind.as_ref()
    }

    /// Optional exact harness instance identifier filter.
    pub fn provider_instance_id(&self) -> Option<&AiHarnessInstanceId> {
        self.provider_instance_id.as_ref()
    }

    /// Optional exact provider model filter.
    pub fn provider_model(&self) -> Option<&str> {
        self.provider_model.as_deref()
    }

    /// Optional inclusive Unix-second lower bound.
    pub const fn created_from(&self) -> Option<i64> {
        self.created_from
    }

    /// Optional exclusive Unix-second upper bound.
    pub const fn created_to(&self) -> Option<i64> {
        self.created_to
    }
}

impl TryFrom<AiUsageDetailFilterInput> for AiUsageDetailFilter {
    type Error = AiError;

    fn try_from(value: AiUsageDetailFilterInput) -> Result<Self, Self::Error> {
        Self::validate(value)
    }
}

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
    /// [`AiUsageSourceFilter::OrmOnly`] or group by
    /// [`AiUsageRollupDimension::Source`] to separate them.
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
    /// Usage record source when grouped by [`AiUsageRollupDimension::Source`].
    pub source: Option<AiUsageRecordSource>,
    /// Provider family when grouped by [`AiUsageRollupDimension::ProviderKind`].
    pub provider_kind: Option<String>,
    /// Harness driver kind when grouped by [`AiUsageRollupDimension::HarnessKind`].
    pub harness_kind: Option<String>,
    /// Isolated harness instance ID when grouped by
    /// [`AiUsageRollupDimension::ProviderInstanceId`].
    pub provider_instance_id: Option<String>,
    /// Exact model identifier when grouped by
    /// [`AiUsageRollupDimension::ProviderModel`].
    pub provider_model: Option<String>,
    /// Owning principal kind when grouped by
    /// [`AiUsageRollupDimension::PrincipalSubject`] under
    /// [`crate::AiUsageReadAccess::WholeScope`]. Always `None` under
    /// [`crate::AiUsageReadAccess::OwnPrincipal`].
    pub principal_kind: Option<String>,
    /// Owning principal subject when grouped by
    /// [`AiUsageRollupDimension::PrincipalSubject`] under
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

/// Complete bounded rollup response returned by [`AiUsageRollupService::usage_rollup`].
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
    /// Creates an empty rollup view for custom [`AiUsageRollupService`]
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
    /// custom [`AiUsageRollupService`] implementations.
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
    /// Creates one detail edge for custom [`AiUsageRollupService`]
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
    /// Creates a detail connection for custom [`AiUsageRollupService`]
    /// implementations.
    pub fn new(edges: Vec<AiUsageDetailEdge>, page_info: PageInfo) -> Self {
        Self { edges, page_info }
    }
}

/// Authenticated bounded usage rollup and 5-channel detail reporting service.
#[async_trait]
pub trait AiUsageRollupService: Send + Sync {
    /// Returns a bounded, IANA-timezone-aware usage rollup under current
    /// [`crate::AiUsageAccessPolicy`] authority.
    ///
    /// # Errors
    ///
    /// Returns an error for denied scope/tenant access, invalid filters,
    /// exceeded scan bounds, corrupt persisted rows, arithmetic overflow, or
    /// database failure.
    async fn usage_rollup(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        query: AiUsageRollupQuery,
    ) -> Result<AiUsageRollupView, AiError>;

    /// Returns one bounded keyset page of 5-channel usage detail facts under
    /// current [`crate::AiUsageAccessPolicy`] authority.
    ///
    /// For ORM-sourced rows, `idx_graphql_orm_ai_usage_entries_created_id`
    /// indexes `(created_at DESC, id DESC)` without a scope prefix, so callers
    /// should supply `created_from` and/or `created_to` in `filter` to keep
    /// database scans bounded on sparse scopes.
    ///
    /// # Errors
    ///
    /// Returns an error for denied scope/tenant access, invalid filters,
    /// corrupt persisted rows, or database failure.
    async fn usage_details(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        filter: AiUsageDetailFilter,
        page: ValidatedKeysetConnection,
    ) -> Result<AiUsageDetailConnection, AiError>;
}

/// One redacted, idempotent external harness usage record submitted by a
/// trusted host ingestion pipeline (ADR-0016 §4).
///
/// The five token channels are strictly disjoint (never double-counted). This
/// type carries accounting metadata only and must never contain prompts,
/// responses, tool arguments, or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AiExternalUsageRecordInput {
    /// Deterministic deduplication key isolated to the request's exact scope
    /// (for example a 64-character lowercase hex SHA-256 digest).
    pub dedupe_key: String,
    /// Harness driver family that produced this usage event.
    pub harness_kind: AiHarnessDriverKind,
    /// Isolated harness instance identifier.
    pub provider_instance_id: AiHarnessInstanceId,
    /// Underlying provider family (for example [`ProviderKind::LocalHarness`],
    /// [`ProviderKind::OpenAi`], or [`ProviderKind::Anthropic`]).
    pub provider_kind: ProviderKind,
    /// External CLI/harness session identifier used for distinct session counts.
    pub external_session_id: String,
    /// Exact model identifier reported on the usage event.
    pub provider_model: String,
    /// Historical event timestamp in Unix seconds.
    pub recorded_at: i64,
    /// Disjoint uncached input tokens.
    pub uncached_input_tokens: u64,
    /// Disjoint cached input read tokens.
    pub cached_input_tokens: u64,
    /// Disjoint cache-creation / cache-write input tokens.
    pub cache_write_input_tokens: u64,
    /// Disjoint standard (non-reasoning) output tokens.
    pub output_tokens: u64,
    /// Disjoint reasoning / thinking output tokens.
    pub reasoning_output_tokens: u64,
    /// Optional host-reported cost microunits (`None` when unpriced).
    pub cost_microunits: Option<u64>,
    /// Optional host-reported cache savings microunits (`None` when unpriced).
    pub cache_savings_microunits: Option<u64>,
}

impl AiExternalUsageRecordInput {
    /// Creates an external usage record with zeroed token counters and no
    /// reported cost; chain [`Self::with_tokens`] and optional cost builders to
    /// populate counts.
    pub fn new(
        dedupe_key: impl Into<String>,
        harness_kind: AiHarnessDriverKind,
        provider_instance_id: AiHarnessInstanceId,
        provider_kind: ProviderKind,
        external_session_id: impl Into<String>,
        provider_model: impl Into<String>,
        recorded_at: i64,
    ) -> Self {
        Self {
            dedupe_key: dedupe_key.into(),
            harness_kind,
            provider_instance_id,
            provider_kind,
            external_session_id: external_session_id.into(),
            provider_model: provider_model.into(),
            recorded_at,
            uncached_input_tokens: 0,
            cached_input_tokens: 0,
            cache_write_input_tokens: 0,
            output_tokens: 0,
            reasoning_output_tokens: 0,
            cost_microunits: None,
            cache_savings_microunits: None,
        }
    }

    /// Sets all five disjoint token channels.
    #[must_use]
    pub const fn with_tokens(
        mut self,
        uncached_input_tokens: u64,
        cached_input_tokens: u64,
        cache_write_input_tokens: u64,
        output_tokens: u64,
        reasoning_output_tokens: u64,
    ) -> Self {
        self.uncached_input_tokens = uncached_input_tokens;
        self.cached_input_tokens = cached_input_tokens;
        self.cache_write_input_tokens = cache_write_input_tokens;
        self.output_tokens = output_tokens;
        self.reasoning_output_tokens = reasoning_output_tokens;
        self
    }

    /// Sets optional host-reported cost microunits.
    #[must_use]
    pub const fn with_cost_microunits(mut self, cost_microunits: u64) -> Self {
        self.cost_microunits = Some(cost_microunits);
        self
    }

    /// Sets optional host-reported cache savings microunits.
    #[must_use]
    pub const fn with_cache_savings_microunits(mut self, cache_savings_microunits: u64) -> Self {
        self.cache_savings_microunits = Some(cache_savings_microunits);
        self
    }
}

/// Host-side request to ingest external harness usage records into the ORM
/// usage rollup ledger.
///
/// # Security boundaries
///
/// - Consent is **never** caller-supplied on this request. Implementations such
///   as [`crate::OrmAiExternalUsageIngestionService`] resolve only the
///   `provider_instance_id`s referenced by the batch server-side against the
///   host's live [`crate::AiHarnessDiscoveryService`] (a fully trusted host
///   boundary) and fail closed with [`AiError::Forbidden`] unless every
///   referenced instance exists in `scope`, is enabled, matches `harness_kind`,
///   and has `usage_access == AiHarnessUsageAccess::Allowed`.
/// - Consent verification runs once before the write transaction opens (so a
///   revocation racing concurrently with an already-verified in-flight batch
///   may still allow that batch to commit).
/// - `owner_principal` is the host-bound local owner attributed to every
///   ingested record, and its tenant boundary (when present) must exactly
///   match `scope.tenant_id`.
/// - Deduplication is scoped by `ai_scope_key(&scope)` + `dedupe_key` so
///   tenants cannot collide with or probe each other's deduplication keys.
/// - Batch ingestion is atomic on payload conflict: if any record conflicts
///   with an already-persisted row for `(scope_key, dedupe_key)`, the entire
///   batch transaction rolls back and zero records from that batch are
///   committed.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct AiExternalUsageIngestionRequest {
    /// Exact owning application scope.
    pub scope: AiScope,
    /// Host-bound owner principal attributed to all records in this batch.
    pub owner_principal: AuthPrincipal,
    /// Bounded batch of external usage records (`<= 1_000`).
    pub records: Vec<AiExternalUsageRecordInput>,
}

impl AiExternalUsageIngestionRequest {
    /// Creates a new external usage ingestion request for `scope` and
    /// `owner_principal`.
    pub fn new(
        scope: AiScope,
        owner_principal: AuthPrincipal,
        records: Vec<AiExternalUsageRecordInput>,
    ) -> Self {
        Self {
            scope,
            owner_principal,
            records,
        }
    }
}

/// Outcome of one idempotent external usage ingestion batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AiExternalUsageIngestionOutcome {
    /// Number of new external usage records inserted.
    pub inserted_count: usize,
    /// Number of exact duplicate `dedupe_key` records skipped idempotently.
    pub duplicate_skipped_count: usize,
}

impl AiExternalUsageIngestionOutcome {
    /// Creates an ingestion outcome for custom
    /// [`AiExternalUsageIngestionService`] implementations.
    pub const fn new(inserted_count: usize, duplicate_skipped_count: usize) -> Self {
        Self {
            inserted_count,
            duplicate_skipped_count,
        }
    }
}

/// Host-side opt-in service for server-verified, consent-gated external harness
/// usage ingestion.
///
/// Never exposed directly as an untrusted GraphQL mutation; hosts call this
/// from verified local-harness ingestion jobs. Consent is verified server-side
/// per harness instance rather than accepted from caller input.
#[async_trait]
pub trait AiExternalUsageIngestionService: Send + Sync {
    /// Ingests one bounded batch of external harness usage records after
    /// verifying per-instance consent server-side with scope-isolated
    /// idempotent deduplication.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when any record's harness instance lacks
    /// live `AiHarnessUsageAccess::Allowed` consent, is disabled, is missing,
    /// has a mismatched `harness_kind`, or when `owner_principal`'s tenant
    /// mismatches `scope.tenant_id`; [`AiError::InvalidInput`] for malformed
    /// records or oversized batches; [`AiError::Conflict`] if an existing
    /// `dedupe_key` in the same scope has a different payload or owner; or
    /// persistence errors on database failure.
    async fn ingest_external_usage(
        &self,
        request: AiExternalUsageIngestionRequest,
    ) -> Result<AiExternalUsageIngestionOutcome, AiError>;
}

/// Composable authenticated query root for 5-channel usage details and bounded
/// IANA-timezone usage rollups.
///
/// Composes alongside [`crate::AiQueryRoot`] and/or [`crate::AiUsageQueryRoot`]
/// without field collisions and is automatically registered as an AI
/// control-plane root so model-invoked tools cannot reach it.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiUsageRollupQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiUsageRollupQueryRoot {
    /// Returns a bounded, IANA-timezone-aware usage rollup with 5-channel
    /// token totals, cache savings, and deduplicated session counts.
    async fn ai_usage_rollup(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        query: AiUsageRollupQueryInput,
    ) -> async_graphql::Result<AiUsageRollupView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let query = AiUsageRollupQuery::try_from(query).map_err(extend)?;
        rollup_service(context)?
            .usage_rollup(&principal, scope.into(), query)
            .await
            .map_err(extend)
    }

    /// Returns a bounded keyset window of 5-channel usage detail facts.
    ///
    /// Supplying `created_from` and/or `created_to` in `filter` is recommended
    /// so ORM usage-entry scans remain bounded by
    /// `idx_graphql_orm_ai_usage_entries_created_id` (`created_at DESC, id DESC`).
    async fn ai_usage_details(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        #[graphql(default)] filter: AiUsageDetailFilterInput,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiUsageDetailConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let filter = AiUsageDetailFilter::try_from(filter).map_err(extend)?;
        let page = if page == KeysetConnectionInput::default() {
            KeysetConnectionInput {
                first: Some(50),
                ..Default::default()
            }
        } else {
            page
        };
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        rollup_service(context)?
            .usage_details(&principal, scope.into(), filter, page)
            .await
            .map_err(extend)
    }
}

fn rollup_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiUsageRollupService>> {
    context
        .data::<Arc<dyn AiUsageRollupService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI usage rollup service is not installed".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}

fn parse_iana_timezone(raw: &str) -> Result<(TimeZone, String), AiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.len() > MAX_AI_USAGE_TIMEZONE_BYTES
        || trimmed.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(
            "invalid AI usage rollup IANA timezone".to_owned(),
        ));
    }
    let tz = BUNDLED_TZDB.get(trimmed).map_err(|_| {
        AiError::InvalidInput("unknown or non-IANA AI usage rollup timezone".to_owned())
    })?;
    let name = tz
        .iana_name()
        .ok_or_else(|| {
            AiError::InvalidInput("unknown or non-IANA AI usage rollup timezone".to_owned())
        })?
        .to_owned();
    Ok((tz, name))
}

fn normalize_optional_filter(
    raw: Option<String>,
    max_len: usize,
    field: &str,
) -> Result<Option<String>, AiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() || trimmed.len() > max_len || trimmed.chars().any(is_control_or_format) {
        return Err(AiError::InvalidInput(format!(
            "invalid AI usage rollup {field}"
        )));
    }
    Ok(Some(trimmed))
}

/// Computed local IANA time bucket bounds and display label.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ComputedTimeBucket {
    pub(crate) start: i64,
    pub(crate) end: i64,
    pub(crate) label: String,
}

/// Computes the exact local IANA timezone bucket (`[start, end)` in Unix
/// seconds and localized label) containing `timestamp`.
pub(crate) fn compute_time_bucket(
    timestamp: i64,
    granularity: AiUsageTimeBucket,
    tz: &TimeZone,
) -> Result<ComputedTimeBucket, AiError> {
    let ts = Timestamp::from_second(timestamp).map_err(|_| {
        AiError::InvalidConfiguration("stored usage timestamp out of range".to_owned())
    })?;
    let local = ts.to_zoned(tz.clone());

    match granularity {
        AiUsageTimeBucket::Hour => {
            let target_key = (local.date(), local.hour(), local.offset().seconds());
            let candidate_start = timestamp
                .saturating_sub(i64::from(local.minute()) * 60 + i64::from(local.second()));
            let start = match local_hour_key(candidate_start, tz) {
                Some(key) if key == target_key => candidate_start,
                _ => {
                    // Handles rare mid-hour DST transitions (for example
                    // Australia/Lord_Howe 30-minute spring-forward) via exact
                    // binary search in [candidate_start, timestamp].
                    let mut lo = candidate_start;
                    let mut hi = timestamp;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        if local_hour_key(mid, tz) == Some(target_key) {
                            hi = mid;
                        } else {
                            lo = mid + 1;
                        }
                    }
                    lo
                }
            };
            let start_local = Timestamp::from_second(start)
                .map_err(|_| {
                    AiError::InvalidConfiguration("computed hour bucket out of range".to_owned())
                })?
                .to_zoned(tz.clone());

            let standard_end = start
                .checked_add(3600)
                .ok_or_else(|| AiError::InvalidConfiguration("hour bucket overflow".to_owned()))?;
            let end = if local_hour_key(standard_end - 1, tz) == Some(target_key) {
                standard_end
            } else {
                let mut lo = start + 1;
                let mut hi = standard_end;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if local_hour_key(mid, tz) == Some(target_key) {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                lo
            };

            Ok(ComputedTimeBucket {
                start,
                end,
                label: format_zoned_rfc3339(&start_local),
            })
        }
        AiUsageTimeBucket::Day => {
            let date = local.date();
            let start = local
                .start_of_day()
                .map_err(|_| {
                    AiError::InvalidConfiguration("cannot resolve local day start".to_owned())
                })?
                .timestamp()
                .as_second();
            let next_date = date.tomorrow().map_err(|_| {
                AiError::InvalidConfiguration("day bucket date overflow".to_owned())
            })?;
            let end = next_date
                .at(0, 0, 0, 0)
                .to_zoned(tz.clone())
                .map_err(|_| {
                    AiError::InvalidConfiguration("cannot resolve next local day start".to_owned())
                })?
                .timestamp()
                .as_second();
            Ok(ComputedTimeBucket {
                start,
                end,
                label: format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
            })
        }
    }
}

fn local_hour_key(ts: i64, tz: &TimeZone) -> Option<(Date, i8, i32)> {
    let zoned = Timestamp::from_second(ts).ok()?.to_zoned(tz.clone());
    Some((zoned.date(), zoned.hour(), zoned.offset().seconds()))
}

fn format_zoned_rfc3339(zoned: &jiff::Zoned) -> String {
    let dt = zoned.datetime();
    let offset_secs = zoned.offset().seconds();
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    let off_h = abs / 3600;
    let off_m = (abs % 3600) / 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        sign,
        off_h,
        off_m
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn utc_ts(y: i16, mo: i8, d: i8, h: i8, mi: i8, s: i8) -> i64 {
        date(y, mo, d)
            .at(h, mi, s, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second()
    }

    #[test]
    fn rollup_query_rejects_fixed_offsets_and_overlong_intervals() {
        assert!(
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(1_700_000_000, 1_700_003_600)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("+05:00")
            )
            .is_err()
        );
        assert!(
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(
                    100,
                    100 + MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS + 1
                )
                .with_time_bucket(AiUsageTimeBucket::Day)
                .with_timezone("UTC")
            )
            .is_err()
        );
    }

    #[test]
    fn iana_dst_spring_forward_and_fall_back_buckets_are_exact() {
        let (ny, ny_name) = parse_iana_timezone("America/New_York").unwrap();
        assert_eq!(ny_name, "America/New_York");

        // 2026-03-08 is US spring-forward (23-hour local day).
        let spring_ts = utc_ts(2026, 3, 8, 12, 0, 0);
        let spring_day = compute_time_bucket(spring_ts, AiUsageTimeBucket::Day, &ny).unwrap();
        assert_eq!(spring_day.label, "2026-03-08");
        assert_eq!(spring_day.end - spring_day.start, 23 * 3600);

        // 2026-11-01 is US fall-back (25-hour local day).
        // 05:30Z = 01:30 EDT (-04:00), 06:30Z = 01:30 EST (-05:00).
        let first_1am = utc_ts(2026, 11, 1, 5, 30, 0);
        let second_1am = utc_ts(2026, 11, 1, 6, 30, 0);
        let fall_day = compute_time_bucket(first_1am, AiUsageTimeBucket::Day, &ny).unwrap();
        assert_eq!(fall_day.label, "2026-11-01");
        assert_eq!(fall_day.end - fall_day.start, 25 * 3600);

        let hour_edt = compute_time_bucket(first_1am, AiUsageTimeBucket::Hour, &ny).unwrap();
        let hour_est = compute_time_bucket(second_1am, AiUsageTimeBucket::Hour, &ny).unwrap();
        assert_ne!(hour_edt.start, hour_est.start);
        assert_eq!(hour_edt.end, hour_est.start);
        assert_eq!(hour_edt.label, "2026-11-01T01:00:00-04:00");
        assert_eq!(hour_est.label, "2026-11-01T01:00:00-05:00");

        // Half-hour timezone: Asia/Kolkata (+05:30).
        let (kolkata, _) = parse_iana_timezone("Asia/Kolkata").unwrap();
        let kolkata_ts = utc_ts(2026, 6, 1, 6, 45, 0);
        let kolkata_hour =
            compute_time_bucket(kolkata_ts, AiUsageTimeBucket::Hour, &kolkata).unwrap();
        assert_eq!(kolkata_hour.label, "2026-06-01T12:00:00+05:30");
        assert_eq!(kolkata_hour.end - kolkata_hour.start, 3600);

        // 30-minute DST jump: Australia/Lord_Howe springs forward 02:00 -> 02:30 on 2026-10-04.
        let (lord_howe, _) = parse_iana_timezone("Australia/Lord_Howe").unwrap();
        let lh_ts = utc_ts(2026, 10, 3, 15, 35, 0);
        let lh_hour = compute_time_bucket(lh_ts, AiUsageTimeBucket::Hour, &lord_howe).unwrap();
        assert_eq!(lh_hour.label, "2026-10-04T02:30:00+11:00");
        assert_eq!(lh_hour.end - lh_hour.start, 1800);

        // Midnight spring-forward: America/Havana skips 2026-03-08 00:00 -> 01:00.
        let (havana, _) = parse_iana_timezone("America/Havana").unwrap();
        let havana_ts = utc_ts(2026, 3, 8, 12, 0, 0);
        let havana_day = compute_time_bucket(havana_ts, AiUsageTimeBucket::Day, &havana).unwrap();
        assert_eq!(havana_day.label, "2026-03-08");
        assert_eq!(havana_day.end - havana_day.start, 23 * 3600);
    }
}
