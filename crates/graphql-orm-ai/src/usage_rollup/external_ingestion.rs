use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiScope, ProviderKind};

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
