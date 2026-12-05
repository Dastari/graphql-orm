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
//! - [`AiExternalUsageIngestionService`] defines an opt-in, consent-gated
//!   (`usage_access == AiHarnessUsageAccess::Allowed`) host-side ingestion
//!   contract using scope-isolated idempotent `dedupe_key`s and explicit
//!   owner-principal attribution;
//! - All 5 token channels (`uncached_input_tokens`, `cached_input_tokens`,
//!   `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`)
//!   are strictly disjoint so their sum equals `total_tokens` with zero
//!   double-counting.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, Enum, ErrorExtensions, InputObject, Object, SimpleObject};
use async_trait::async_trait;
use chrono::{DateTime, LocalResult, NaiveDate, Offset, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use graphql_orm::graphql::pagination::{
    KeysetConnectionInput, PageInfo, ValidatedKeysetConnection,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::harness_text::is_control_or_format;
use crate::{
    AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessUsageAccess, AiProviderKindInput,
    AiScope, AiScopeInput, ProviderKind,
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

/// Provenance source of one usage fact.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Enum,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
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
pub enum AiUsageSourceFilter {
    /// Include both ORM-managed and ingested external usage records.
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
pub struct AiUsageRollupQueryInput {
    /// Inclusive Unix-second lower bound (`>= 0`).
    pub created_from: i64,
    /// Exclusive Unix-second upper bound (`created_from < created_to`, span
    /// `<= 366 days`).
    pub created_to: i64,
    /// Optional hour or day time bucketing.
    pub time_bucket: Option<AiUsageTimeBucket>,
    /// IANA timezone name (for example `"UTC"`, `"America/New_York"`,
    /// `"Australia/Sydney"`). Defaults to `"UTC"`. Fixed numeric offsets such
    /// as `"+05:00"` are rejected.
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

/// Validated bounded rollup query passed to [`AiUsageRollupService`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiUsageRollupQuery {
    created_from: i64,
    created_to: i64,
    time_bucket: Option<AiUsageTimeBucket>,
    timezone: Tz,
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
            || DateTime::<Utc>::from_timestamp(input.created_from, 0).is_none()
            || DateTime::<Utc>::from_timestamp(input.created_to, 0).is_none()
        {
            return Err(AiError::InvalidInput(
                "invalid AI usage rollup time interval".to_owned(),
            ));
        }

        let timezone = match input.timezone {
            None => Tz::UTC,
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

    /// Validated canonical IANA timezone name.
    pub fn timezone_name(&self) -> &'static str {
        self.timezone.name()
    }

    pub(crate) const fn timezone(&self) -> Tz {
        self.timezone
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
    /// Sum of settled cost microunits across priced records.
    pub cost_microunits: i64,
    /// Sum of cache-savings microunits across records with known cache savings.
    pub cache_savings_microunits: i64,
    /// Total matched usage records.
    pub record_count: i64,
    /// Number of matched usage records without a settled cost (`cost_microunits == None`).
    pub unpriced_record_count: i64,
}

/// One grouped usage rollup bucket.
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiUsageRollupBucketView {
    /// Inclusive Unix-second start of the local IANA time bucket, when
    /// `time_bucket` was requested.
    pub bucket_start: Option<i64>,
    /// Exclusive Unix-second end of the local IANA time bucket, when
    /// `time_bucket` was requested.
    pub bucket_end: Option<i64>,
    /// Canonical localized label (`YYYY-MM-DDTHH:MM:SS±HH:MM` for `Hour`,
    /// `YYYY-MM-DD` for `Day`), when `time_bucket` was requested.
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
    /// Sum of settled cost microunits across priced records in this bucket.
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
pub struct AiUsageRollupView {
    /// Inclusive Unix-second lower bound applied to the query.
    pub created_from: i64,
    /// Exclusive Unix-second upper bound applied to the query.
    pub created_to: i64,
    /// Canonical IANA timezone applied for time bucketing.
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

/// One immutable 5-channel usage detail fact (strictly additive companion to
/// [`crate::AiUsageView`]).
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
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
    /// Settled cost microunits, when priced.
    pub cost_microunits: Option<i64>,
    /// Settled cache savings microunits, when priced.
    pub cache_savings_microunits: Option<i64>,
    /// Event/commit timestamp in Unix seconds.
    pub created_at: i64,
}

/// One keyset edge in [`AiUsageDetailConnection`].
#[derive(Clone, Debug, PartialEq, Eq, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiUsageDetailEdge {
    /// Immutable 5-channel usage detail fact.
    pub node: AiUsageDetailView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

/// Bounded keyset connection of 5-channel usage detail facts.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiUsageDetailConnection {
    /// Bounded result edges.
    pub edges: Vec<AiUsageDetailEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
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
    /// Optional host-settled cost microunits (`None` when unpriced).
    pub cost_microunits: Option<u64>,
    /// Optional host-settled cache savings microunits (`None` when unpriced).
    pub cache_savings_microunits: Option<u64>,
}

/// Host-side, consent-gated request to ingest external harness usage records
/// into the ORM usage rollup ledger.
///
/// # Security boundaries
///
/// - Ingestion is refused fail-closed with [`AiError::Forbidden`] unless
///   `usage_access == AiHarnessUsageAccess::Allowed`.
/// - `owner_principal` is the host-bound local owner attributed to every
///   ingested record, and its tenant boundary (when present) must exactly
///   match `scope.tenant_id`.
/// - Deduplication is scoped by `ai_scope_key(&scope)` + `dedupe_key` so
///   tenants cannot collide with or probe each other's deduplication keys.
#[derive(Clone, Debug)]
pub struct AiExternalUsageIngestionRequest {
    /// Exact owning application scope.
    pub scope: AiScope,
    /// Host-bound owner principal attributed to all records in this batch.
    pub owner_principal: AuthPrincipal,
    /// Live per-instance usage consent state; must be
    /// [`AiHarnessUsageAccess::Allowed`].
    pub usage_access: AiHarnessUsageAccess,
    /// Bounded batch of external usage records (`<= 1_000`).
    pub records: Vec<AiExternalUsageRecordInput>,
}

/// Outcome of one idempotent external usage ingestion batch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiExternalUsageIngestionOutcome {
    /// Number of new external usage records inserted.
    pub inserted_count: usize,
    /// Number of exact duplicate `dedupe_key` records skipped idempotently.
    pub duplicate_skipped_count: usize,
}

/// Host-side opt-in service for consent-gated external harness usage ingestion.
///
/// Never exposed directly as an untrusted GraphQL mutation; hosts call this
/// from verified local-harness ingestion jobs after enforcing consent and
/// owner attribution.
#[async_trait]
pub trait AiExternalUsageIngestionService: Send + Sync {
    /// Ingests one bounded, consent-gated batch of external harness usage
    /// records with scope-isolated idempotent deduplication.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when `usage_access` is not
    /// [`AiHarnessUsageAccess::Allowed`] or when `owner_principal`'s tenant
    /// mismatches `scope.tenant_id`, [`AiError::InvalidInput`] for malformed
    /// records or oversized batches, [`AiError::Conflict`] if an existing
    /// `dedupe_key` in the same scope has a different payload, or persistence
    /// errors on database failure.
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

fn parse_iana_timezone(raw: &str) -> Result<Tz, AiError> {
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
    Tz::from_str(trimmed).map_err(|_| {
        AiError::InvalidInput("unknown or non-IANA AI usage rollup timezone".to_owned())
    })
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
/// seconds and canonical localized label) containing `timestamp`.
pub(crate) fn compute_time_bucket(
    timestamp: i64,
    granularity: AiUsageTimeBucket,
    tz: Tz,
) -> Result<ComputedTimeBucket, AiError> {
    let utc = DateTime::<Utc>::from_timestamp(timestamp, 0).ok_or_else(|| {
        AiError::InvalidConfiguration("stored usage timestamp out of range".to_owned())
    })?;
    let local = utc.with_timezone(&tz);

    match granularity {
        AiUsageTimeBucket::Hour => {
            let target_key = (
                local.date_naive(),
                local.hour(),
                local.offset().fix().local_minus_utc(),
            );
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
            let start_local = DateTime::<Utc>::from_timestamp(start, 0)
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("computed hour bucket out of range".to_owned())
                })?
                .with_timezone(&tz);

            // Standard hour ends at start + 3600 unless a mid-hour transition
            // shortens the local hour; binary-search [start + 1, start + 3600]
            // when the instant just before start + 3600 leaves target_key.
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
                label: start_local.to_rfc3339(),
            })
        }
        AiUsageTimeBucket::Day => {
            let date = local.date_naive();
            let start = start_of_local_day(date, tz, Some(timestamp))?;
            let next_date = date.succ_opt().ok_or_else(|| {
                AiError::InvalidConfiguration("day bucket date overflow".to_owned())
            })?;
            let end = start_of_local_day(next_date, tz, None)?;
            Ok(ComputedTimeBucket {
                start,
                end,
                label: date.format("%Y-%m-%d").to_string(),
            })
        }
    }
}

fn local_hour_key(ts: i64, tz: Tz) -> Option<(NaiveDate, u32, i32)> {
    let local = DateTime::<Utc>::from_timestamp(ts, 0)?.with_timezone(&tz);
    Some((
        local.date_naive(),
        local.hour(),
        local.offset().fix().local_minus_utc(),
    ))
}

fn start_of_local_day(date: NaiveDate, tz: Tz, hint_ts: Option<i64>) -> Result<i64, AiError> {
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| AiError::InvalidConfiguration("invalid midnight".to_owned()))?;
    match tz.from_local_datetime(&midnight) {
        LocalResult::Single(dt) => Ok(dt.timestamp()),
        LocalResult::Ambiguous(earliest, _) => Ok(earliest.timestamp()),
        LocalResult::None => {
            // Midnight itself does not exist due to a midnight spring-forward
            // transition (for example America/Havana or historical
            // America/Sao_Paulo). Search for the earliest UTC second whose
            // local date equals `date`.
            let approx_hi = match hint_ts {
                Some(ts) => ts,
                None => {
                    let noon = date.and_hms_opt(12, 0, 0).ok_or_else(|| {
                        AiError::InvalidConfiguration("invalid local noon".to_owned())
                    })?;
                    match tz.from_local_datetime(&noon) {
                        LocalResult::Single(dt) => dt.timestamp(),
                        LocalResult::Ambiguous(dt, _) => dt.timestamp(),
                        LocalResult::None => {
                            return Err(AiError::InvalidConfiguration(
                                "cannot resolve local day start".to_owned(),
                            ));
                        }
                    }
                }
            };
            let mut lo = approx_hi.saturating_sub(86_400);
            let mut hi = approx_hi;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let mid_date = DateTime::<Utc>::from_timestamp(mid, 0)
                    .ok_or_else(|| {
                        AiError::InvalidConfiguration("timestamp out of range".to_owned())
                    })?
                    .with_timezone(&tz)
                    .date_naive();
                if mid_date >= date {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            Ok(lo)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollup_query_rejects_fixed_offsets_and_overlong_intervals() {
        assert!(
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: 1_700_000_000,
                created_to: 1_700_003_600,
                time_bucket: Some(AiUsageTimeBucket::Hour),
                timezone: Some("+05:00".to_owned()),
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: None,
                max_buckets: None,
            })
            .is_err()
        );
        assert!(
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: 100,
                created_to: 100 + MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS + 1,
                time_bucket: Some(AiUsageTimeBucket::Day),
                timezone: Some("UTC".to_owned()),
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: None,
                max_buckets: None,
            })
            .is_err()
        );
    }

    #[test]
    fn iana_dst_spring_forward_and_fall_back_buckets_are_exact() {
        let ny: Tz = "America/New_York".parse().unwrap();

        // 2026-03-08 is US spring-forward (23-hour local day).
        // 2026-03-08T12:00:00Z is 08:00 EDT (-04:00).
        let spring_ts = Utc
            .with_ymd_and_hms(2026, 3, 8, 12, 0, 0)
            .unwrap()
            .timestamp();
        let spring_day = compute_time_bucket(spring_ts, AiUsageTimeBucket::Day, ny).unwrap();
        assert_eq!(spring_day.label, "2026-03-08");
        assert_eq!(spring_day.end - spring_day.start, 23 * 3600);

        // 2026-11-01 is US fall-back (25-hour local day).
        // 05:30Z = 01:30 EDT (-04:00), 06:30Z = 01:30 EST (-05:00).
        let first_1am = Utc
            .with_ymd_and_hms(2026, 11, 1, 5, 30, 0)
            .unwrap()
            .timestamp();
        let second_1am = Utc
            .with_ymd_and_hms(2026, 11, 1, 6, 30, 0)
            .unwrap()
            .timestamp();
        let fall_day = compute_time_bucket(first_1am, AiUsageTimeBucket::Day, ny).unwrap();
        assert_eq!(fall_day.label, "2026-11-01");
        assert_eq!(fall_day.end - fall_day.start, 25 * 3600);

        let hour_edt = compute_time_bucket(first_1am, AiUsageTimeBucket::Hour, ny).unwrap();
        let hour_est = compute_time_bucket(second_1am, AiUsageTimeBucket::Hour, ny).unwrap();
        assert_ne!(hour_edt.start, hour_est.start);
        assert_eq!(hour_edt.end, hour_est.start);
        assert_eq!(hour_edt.label, "2026-11-01T01:00:00-04:00");
        assert_eq!(hour_est.label, "2026-11-01T01:00:00-05:00");

        // Half-hour timezone: Asia/Kolkata (+05:30).
        let kolkata: Tz = "Asia/Kolkata".parse().unwrap();
        let kolkata_ts = Utc
            .with_ymd_and_hms(2026, 6, 1, 6, 45, 0)
            .unwrap()
            .timestamp();
        let kolkata_hour =
            compute_time_bucket(kolkata_ts, AiUsageTimeBucket::Hour, kolkata).unwrap();
        assert_eq!(kolkata_hour.label, "2026-06-01T12:00:00+05:30");
        assert_eq!(kolkata_hour.end - kolkata_hour.start, 3600);

        // 30-minute DST jump: Australia/Lord_Howe springs forward 02:00 -> 02:30 on 2026-10-04.
        let lord_howe: Tz = "Australia/Lord_Howe".parse().unwrap();
        // 2026-10-03T15:35:00Z is 2026-10-04T02:35:00+11:00.
        let lh_ts = Utc
            .with_ymd_and_hms(2026, 10, 3, 15, 35, 0)
            .unwrap()
            .timestamp();
        let lh_hour = compute_time_bucket(lh_ts, AiUsageTimeBucket::Hour, lord_howe).unwrap();
        assert_eq!(lh_hour.label, "2026-10-04T02:30:00+11:00");
        assert_eq!(lh_hour.end - lh_hour.start, 1800);
    }
}
