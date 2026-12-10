use std::collections::BTreeSet;

use async_graphql::InputObject;
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::harness_text::is_control_or_format;
use crate::{AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiProviderKindInput};

use super::constants::{
    DEFAULT_AI_USAGE_ROLLUP_BUCKETS, MAX_AI_USAGE_ROLLUP_BUCKETS, MAX_AI_USAGE_TIMESTAMP_SECONDS,
    MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS, MAXIMUM_MODEL_LENGTH, MAXIMUM_SUBJECT_LENGTH,
};
use super::time_bucket::parse_iana_timezone;
use super::types::{AiUsageRollupDimension, AiUsageSourceFilter, AiUsageTimeBucket};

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

/// Validated bounded rollup query passed to [`AiUsageRollupService`](super::AiUsageRollupService).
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

pub(super) fn normalize_optional_filter(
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
