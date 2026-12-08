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

mod constants;
mod detail_filter;
mod external_ingestion;
mod graphql;
mod query;
mod service;
mod time_bucket;
mod types;
mod views;

#[cfg(test)]
mod tests;

pub use constants::{
    DEFAULT_AI_USAGE_ROLLUP_BUCKETS, MAX_AI_EXTERNAL_SESSION_ID_BYTES,
    MAX_AI_EXTERNAL_USAGE_INGEST_BATCH, MAX_AI_USAGE_DEDUPE_KEY_BYTES, MAX_AI_USAGE_ROLLUP_BUCKETS,
    MAX_AI_USAGE_TIMESTAMP_SECONDS, MAX_AI_USAGE_TIMEZONE_BYTES,
    MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS,
};
pub use detail_filter::{AiUsageDetailFilter, AiUsageDetailFilterInput};
pub use external_ingestion::{
    AiExternalUsageIngestionOutcome, AiExternalUsageIngestionRequest,
    AiExternalUsageIngestionService, AiExternalUsageRecordInput,
};
pub use graphql::AiUsageRollupQueryRoot;
pub use query::{AiUsageRollupQuery, AiUsageRollupQueryInput};
pub use service::AiUsageRollupService;
pub(crate) use time_bucket::{ComputedTimeBucket, compute_time_bucket};
pub use types::{
    AiUsageRecordSource, AiUsageRollupDimension, AiUsageSourceFilter, AiUsageTimeBucket,
};
pub use views::{
    AiUsageDetailConnection, AiUsageDetailEdge, AiUsageDetailView, AiUsageRollupBucketView,
    AiUsageRollupTotalsView, AiUsageRollupView,
};
