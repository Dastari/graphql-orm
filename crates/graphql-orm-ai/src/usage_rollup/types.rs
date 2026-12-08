use async_graphql::Enum;
use serde::{Deserialize, Serialize};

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
    /// [`AiExternalUsageIngestionService`](super::AiExternalUsageIngestionService).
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

/// Non-time grouping dimension supported by [`AiUsageRollupService::usage_rollup`](super::AiUsageRollupService::usage_rollup).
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
