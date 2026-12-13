//! ORM-backed 5-channel usage detail reporting, bounded IANA-timezone rollup
//! queries, and server-verified consent-gated external usage ingestion.

mod aggregation;
mod details;
mod external_record;
mod ingestion;
mod limits;
mod normalization;
mod rollup;
mod service;
#[cfg(all(test, not(feature = "_mssql")))]
mod tests;
mod validation;

pub use ingestion::OrmAiExternalUsageIngestionService;
pub use limits::AiUsageRollupLimits;
pub use service::OrmAiUsageRollupService;
