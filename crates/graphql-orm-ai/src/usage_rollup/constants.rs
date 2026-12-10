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

pub(super) const MAXIMUM_MODEL_LENGTH: usize = 200;
pub(super) const MAXIMUM_SUBJECT_LENGTH: usize = 512;
