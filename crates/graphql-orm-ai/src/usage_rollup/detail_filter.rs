use async_graphql::InputObject;

use crate::{AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiProviderKindInput};

use super::constants::{
    MAX_AI_USAGE_TIMESTAMP_SECONDS, MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS, MAXIMUM_MODEL_LENGTH,
};
use super::query::normalize_optional_filter;
use super::types::AiUsageRecordSource;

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

/// Validated 5-channel usage detail filter passed to [`AiUsageRollupService`](super::AiUsageRollupService).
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
