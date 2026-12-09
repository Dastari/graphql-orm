//! Reconciliation claim proof and matched-receipt binding for OpenAI background execution.

use agql_auth::PrincipalReference;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AiBudgetReservationId, AiRunId, DataClassification};

/// Exact owner/generation/row-version proof for one background reconciliation
/// claim.
///
/// Fields are private so a caller cannot manufacture or alter a claim. The
/// value grants no provider credential, retrieval, egress, budget, output, or
/// run-mutation authority. Every operation reloads the durable row and checks
/// the owner, generation, expiry, immutable response binding, and row version.
/// A later retrieval service must independently rehydrate the stored current
/// principal before provider egress.
#[derive(Clone, PartialEq, Eq)]
pub struct AiOpenAiBackgroundReconciliationClaim {
    pub(in crate::orm_background) submission_id: Uuid,
    pub(in crate::orm_background) submission_key: String,
    pub(in crate::orm_background) session_id: crate::AiSessionId,
    pub(in crate::orm_background) run_id: AiRunId,
    pub(in crate::orm_background) attempt_id: Uuid,
    pub(in crate::orm_background) original_lease_generation: i64,
    pub(in crate::orm_background) principal_reference: PrincipalReference,
    pub(in crate::orm_background) worker_id: String,
    pub(in crate::orm_background) reconciliation_generation: i64,
    pub(in crate::orm_background) reconciliation_lease_expires_at: OffsetDateTime,
    pub(in crate::orm_background) row_version: i64,
    pub(in crate::orm_background) retry_count: u32,
    pub(in crate::orm_background) reconciliation_deadline: OffsetDateTime,
    pub(in crate::orm_background) provider_profile_id: String,
    pub(in crate::orm_background) provider_model: String,
    pub(in crate::orm_background) maximum_output_tokens: u64,
    pub(in crate::orm_background) provider_store: bool,
    pub(in crate::orm_background) provider_response_id: String,
    pub(in crate::orm_background) provider_created_at: i64,
    pub(in crate::orm_background) request_hash: String,
    pub(in crate::orm_background) budget_reservation_id: AiBudgetReservationId,
    pub(in crate::orm_background) original_egress_decision_id: Uuid,
    pub(in crate::orm_background) original_egress_manifest_hash: String,
    pub(in crate::orm_background) original_egress_destination: String,
    pub(in crate::orm_background) original_maximum_classification: DataClassification,
    pub(in crate::orm_background) retrieval_egress_decision_id: Option<Uuid>,
    pub(in crate::orm_background) scope_kind: String,
    pub(in crate::orm_background) scope_id: String,
    pub(in crate::orm_background) tenant_id: Option<String>,
    pub(in crate::orm_background) matched_receipt: Option<MatchedBackgroundReceipt>,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::orm_background) struct MatchedBackgroundReceipt {
    pub(in crate::orm_background) id: Uuid,
    pub(in crate::orm_background) provider_kind: String,
    pub(in crate::orm_background) provider_event_kind: String,
}

impl AiOpenAiBackgroundReconciliationClaim {
    /// Opaque durable background submission identifier.
    pub const fn submission_id(&self) -> Uuid {
        self.submission_id
    }

    /// Owning run.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Original provider-crossing attempt.
    pub const fn attempt_id(&self) -> Uuid {
        self.attempt_id
    }

    /// Original run fencing generation bound to the provider request.
    pub const fn original_lease_generation(&self) -> i64 {
        self.original_lease_generation
    }

    /// Current reconciliation worker owner.
    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    /// Monotonic reconciliation fencing generation.
    pub const fn reconciliation_generation(&self) -> i64 {
        self.reconciliation_generation
    }

    /// Current claim expiry.
    pub const fn reconciliation_lease_expires_at(&self) -> OffsetDateTime {
        self.reconciliation_lease_expires_at
    }

    /// Number of prior nonterminal releases.
    pub const fn retry_count(&self) -> u32 {
        self.retry_count
    }

    /// Immutable provider-response availability deadline.
    pub const fn reconciliation_deadline(&self) -> OffsetDateTime {
        self.reconciliation_deadline
    }
}

impl std::fmt::Debug for AiOpenAiBackgroundReconciliationClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiOpenAiBackgroundReconciliationClaim")
            .field("submission_id", &"[REDACTED]")
            .field("submission_key", &"[REDACTED]")
            .field("session_id", &"[REDACTED]")
            .field("run_id", &"[REDACTED]")
            .field("attempt_id", &"[REDACTED]")
            .field("original_lease_generation", &self.original_lease_generation)
            .field("principal_reference", &"[REDACTED]")
            .field("worker_id", &self.worker_id)
            .field("reconciliation_generation", &self.reconciliation_generation)
            .field(
                "reconciliation_lease_expires_at",
                &self.reconciliation_lease_expires_at,
            )
            .field("retry_count", &self.retry_count)
            .field("reconciliation_deadline", &self.reconciliation_deadline)
            .field("provider_profile_id", &"[REDACTED]")
            .field("provider_model", &self.provider_model)
            .field("maximum_output_tokens", &self.maximum_output_tokens)
            .field("provider_store", &self.provider_store)
            .field("provider_response_id", &"[REDACTED]")
            .field("provider_created_at", &self.provider_created_at)
            .field("request_hash", &"[REDACTED]")
            .field("budget_reservation_id", &"[REDACTED]")
            .field("original_egress_decision_id", &"[REDACTED]")
            .field("original_egress_manifest_hash", &"[REDACTED]")
            .field("original_egress_destination", &"[REDACTED]")
            .field(
                "original_maximum_classification",
                &self.original_maximum_classification,
            )
            .field("retrieval_egress_decision_id", &"[REDACTED]")
            .field("scope_kind", &self.scope_kind)
            .field("scope_id", &"[REDACTED]")
            .field("tenant_id", &"[REDACTED]")
            .field(
                "matched_receipt",
                &self.matched_receipt.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}
