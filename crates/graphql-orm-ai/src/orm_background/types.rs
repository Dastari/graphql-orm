//! Value types, configuration limits, and state proofs for OpenAI background execution.

use agql_auth::PrincipalReference;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    AiBudgetReservationId, AiError, AiRunId, DataClassification, ProviderBackgroundObservation,
};

pub(super) const MAXIMUM_TEMPORARY_RESPONSE_WINDOW: Duration = Duration::minutes(10);
pub(super) const MAXIMUM_STORED_RESPONSE_WINDOW: Duration = Duration::days(30);
const MAXIMUM_RECONCILIATION_LEASE_TTL: Duration = Duration::minutes(5);
const MAXIMUM_RECONCILIATION_RETRY_DELAY: Duration = Duration::hours(1);
const MAXIMUM_BACKGROUND_RETRIEVAL_BYTES: usize = 64 * 1024 * 1024;
const MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS: usize = 4_096;
const MAXIMUM_BACKGROUND_RETRIEVAL_TIMEOUT: Duration = Duration::minutes(5);
pub(super) const MAXIMUM_BACKGROUND_PRINCIPAL_AGE: Duration = Duration::hours(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackgroundSubmissionState {
    Prepared,
    WaitingProvider,
    Reconciling,
    Completed,
    Failed,
    Cancelled,
    RecoveryRequired,
}

impl BackgroundSubmissionState {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::WaitingProvider => "waiting_provider",
            Self::Reconciling => "reconciling",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::RecoveryRequired => "recovery_required",
        }
    }

    pub(super) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "prepared" => Some(Self::Prepared),
            "waiting_provider" => Some(Self::WaitingProvider),
            "reconciling" => Some(Self::Reconciling),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "recovery_required" => Some(Self::RecoveryRequired),
            _ => None,
        }
    }
}

/// Deployment-reviewed OpenAI response-availability windows used to capture a
/// fixed terminal-reconciliation deadline.
///
/// These windows are deliberately shorter than or equal to OpenAI's documented
/// provider-side application-state periods. They are availability limits, not
/// authorization to retain or disclose provider output. The exact
/// `provider_response` egress and retention proof remains mandatory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiOpenAiBackgroundReconciliationWindows {
    temporary_response: Duration,
    stored_response: Duration,
}

impl AiOpenAiBackgroundReconciliationWindows {
    /// Creates fixed response-availability windows for new submissions.
    ///
    /// The temporary window applies when the acknowledgement reports
    /// `store: false`; the stored window applies to `store: true`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both windows are at
    /// least one second and do not exceed the compiled ten-minute temporary
    /// and thirty-day stored-response ceilings.
    pub fn new(temporary_response: Duration, stored_response: Duration) -> Result<Self, AiError> {
        if temporary_response < Duration::SECOND
            || temporary_response > MAXIMUM_TEMPORARY_RESPONSE_WINDOW
            || stored_response < Duration::SECOND
            || stored_response > MAXIMUM_STORED_RESPONSE_WINDOW
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background reconciliation windows".to_owned(),
            ));
        }
        Ok(Self {
            temporary_response,
            stored_response,
        })
    }

    pub(super) fn for_storage(self, stored: bool) -> Duration {
        if stored {
            self.stored_response
        } else {
            self.temporary_response
        }
    }
}

impl Default for AiOpenAiBackgroundReconciliationWindows {
    fn default() -> Self {
        Self {
            temporary_response: Duration::minutes(5),
            stored_response: Duration::days(29),
        }
    }
}

/// Durable content-free result of one accepted OpenAI background submission.
///
/// The result proves an exact original run/attempt/fence/profile/response
/// binding. It does not grant provider retrieval, receipt processing, budget
/// settlement, output persistence, or run-completion authority.
#[derive(Clone, PartialEq, Eq)]
pub struct AiOpenAiBackgroundSubmission {
    pub(super) submission_id: Uuid,
    pub(super) run_id: AiRunId,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_profile_id: String,
    pub(super) provider_model: String,
    pub(super) maximum_output_tokens: u64,
    pub(super) provider_store: bool,
    pub(super) provider_response_id: String,
    pub(super) provider_status: String,
    pub(super) budget_reservation_id: AiBudgetReservationId,
}

impl AiOpenAiBackgroundSubmission {
    /// Opaque durable submission identifier echoed in provider metadata.
    pub const fn submission_id(&self) -> Uuid {
        self.submission_id
    }

    /// Owning run.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Original attempt that crossed the provider boundary.
    pub const fn attempt_id(&self) -> Uuid {
        self.attempt_id
    }

    /// Original monotonically increasing fencing generation.
    pub const fn lease_generation(&self) -> i64 {
        self.lease_generation
    }

    /// Exact logical provider profile.
    pub fn provider_profile_id(&self) -> &str {
        &self.provider_profile_id
    }

    /// Exact requested model/routing key.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Exact provider-enforced output-token ceiling.
    pub const fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }

    /// Whether the provider reports durable response storage.
    pub const fn provider_store(&self) -> bool {
        self.provider_store
    }

    /// Provider response identifier returned by the create acknowledgement.
    pub fn provider_response_id(&self) -> &str {
        &self.provider_response_id
    }

    /// Provider status returned by the create acknowledgement.
    pub fn provider_status(&self) -> &str {
        &self.provider_status
    }

    /// Atomic reservation held uncertain until terminal reconciliation.
    pub const fn budget_reservation_id(&self) -> AiBudgetReservationId {
        self.budget_reservation_id
    }
}

impl std::fmt::Debug for AiOpenAiBackgroundSubmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiOpenAiBackgroundSubmission")
            .field("submission_id", &"[REDACTED]")
            .field("run_id", &"[REDACTED]")
            .field("attempt_id", &"[REDACTED]")
            .field("lease_generation", &self.lease_generation)
            .field("provider_profile_id", &"[REDACTED]")
            .field("provider_model", &self.provider_model)
            .field("maximum_output_tokens", &self.maximum_output_tokens)
            .field("provider_store", &self.provider_store)
            .field("provider_response_id", &"[REDACTED]")
            .field("provider_status", &self.provider_status)
            .field("budget_reservation_id", &"[REDACTED]")
            .finish()
    }
}

/// Deployment-owned bounds for durable OpenAI background reconciliation
/// claims.
///
/// These limits bound database scans, lease lifetimes, nonterminal retry
/// scheduling, and serialization retries. They do not authorize provider
/// retrieval or extend a submission's immutable response-availability
/// deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiOpenAiBackgroundReconciliationLimits {
    pub(super) lease_ttl: Duration,
    pub(super) maximum_retry_delay: Duration,
    pub(super) maximum_candidate_scan: usize,
    pub(super) maximum_retries: u32,
    pub(super) maximum_transaction_retries: usize,
}

impl AiOpenAiBackgroundReconciliationLimits {
    /// Creates validated background reconciliation worker limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the lease and retry
    /// delay are at least one second and no greater than five minutes and one
    /// hour respectively, the candidate scan is within `1..=256`, the retry
    /// ceiling is at most 100, and transaction retries are at most 16.
    pub fn new(
        lease_ttl: Duration,
        maximum_retry_delay: Duration,
        maximum_candidate_scan: usize,
        maximum_retries: u32,
        maximum_transaction_retries: usize,
    ) -> Result<Self, AiError> {
        if lease_ttl < Duration::SECOND
            || lease_ttl > MAXIMUM_RECONCILIATION_LEASE_TTL
            || maximum_retry_delay < Duration::SECOND
            || maximum_retry_delay > MAXIMUM_RECONCILIATION_RETRY_DELAY
            || !(1..=256).contains(&maximum_candidate_scan)
            || maximum_retries > 100
            || maximum_transaction_retries > 16
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background reconciliation limits".to_owned(),
            ));
        }
        Ok(Self {
            lease_ttl,
            maximum_retry_delay,
            maximum_candidate_scan,
            maximum_retries,
            maximum_transaction_retries,
        })
    }

    /// Returns the lifetime of each newly issued or renewed claim.
    pub const fn lease_ttl(&self) -> Duration {
        self.lease_ttl
    }

    /// Returns the maximum rows considered by one claim pass.
    pub const fn maximum_candidate_scan(&self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiOpenAiBackgroundReconciliationLimits {
    fn default() -> Self {
        Self {
            lease_ttl: Duration::minutes(1),
            maximum_retry_delay: Duration::minutes(5),
            maximum_candidate_scan: 64,
            maximum_retries: 16,
            maximum_transaction_retries: 8,
        }
    }
}

/// Fixed logical OpenAI route used for current background-response retrieval.
///
/// The route contains no URL or credential. The native adapter remains fixed
/// to OpenAI's official Responses endpoint and resolves its registered secret
/// just in time. A retrieval claim must match both the logical profile and the
/// original audited destination before a current egress decision can be bound.
#[derive(Clone, PartialEq, Eq)]
pub struct AiOpenAiBackgroundRetrievalRoute {
    pub(super) provider_profile_id: String,
    pub(super) destination: String,
    pub(super) residency: Option<String>,
    pub(super) policy_version: String,
    pub(super) consent_reference: Option<String>,
}

impl std::fmt::Debug for AiOpenAiBackgroundRetrievalRoute {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiOpenAiBackgroundRetrievalRoute")
            .field("provider_profile_id", &"[REDACTED]")
            .field("destination", &self.destination)
            .field("residency", &self.residency)
            .field("policy_version", &self.policy_version)
            .field("consent_reference", &"[REDACTED]")
            .finish()
    }
}

impl AiOpenAiBackgroundRetrievalRoute {
    /// Creates a fixed logical retrieval route.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for empty, oversized, or
    /// control-character profile, destination, or policy values.
    pub fn new(
        provider_profile_id: impl Into<String>,
        destination: impl Into<String>,
        policy_version: impl Into<String>,
    ) -> Result<Self, AiError> {
        let route = Self {
            provider_profile_id: provider_profile_id.into(),
            destination: destination.into(),
            residency: None,
            policy_version: policy_version.into(),
            consent_reference: None,
        };
        route.validate()?;
        Ok(route)
    }

    /// Adds a reviewed processing residency/region class.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, oversized, or
    /// control-character value.
    pub fn with_residency(mut self, residency: impl Into<String>) -> Result<Self, AiError> {
        self.residency = Some(residency.into());
        self.validate()?;
        Ok(self)
    }

    /// Adds a current purpose-bound consent/grant reference.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, oversized, or
    /// control-character value.
    pub fn with_consent_reference(
        mut self,
        consent_reference: impl Into<String>,
    ) -> Result<Self, AiError> {
        self.consent_reference = Some(consent_reference.into());
        self.validate()?;
        Ok(self)
    }

    fn validate(&self) -> Result<(), AiError> {
        let valid = |value: &str, maximum: usize| {
            !value.trim().is_empty()
                && value.len() <= maximum
                && !value.chars().any(char::is_control)
        };
        if !valid(&self.provider_profile_id, 200)
            || !valid(&self.destination, 1_024)
            || !valid(&self.policy_version, 256)
            || self
                .residency
                .as_deref()
                .is_some_and(|value| !valid(value, 256))
            || self
                .consent_reference
                .as_deref()
                .is_some_and(|value| !valid(value, 1_024))
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background retrieval route".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Deployment-owned bounds for one exact OpenAI background response GET.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiOpenAiBackgroundRetrievalLimits {
    pub(super) maximum_response_bytes: usize,
    pub(super) maximum_visible_bytes: usize,
    pub(super) maximum_output_items: usize,
    pub(super) maximum_content_items: usize,
    pub(super) maximum_request_timeout: Duration,
    pub(super) maximum_principal_age: Duration,
}

impl AiOpenAiBackgroundRetrievalLimits {
    /// Creates fixed response, normalization, transport, and authority bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless byte bounds are
    /// positive and at most 64 MiB, visible bytes do not exceed the full body,
    /// item counts are within `1..=4096`, request timeout is at most five
    /// minutes, and principal age is at most one hour.
    pub fn new(
        maximum_response_bytes: usize,
        maximum_visible_bytes: usize,
        maximum_output_items: usize,
        maximum_content_items: usize,
        maximum_request_timeout: Duration,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if maximum_response_bytes == 0
            || maximum_response_bytes > MAXIMUM_BACKGROUND_RETRIEVAL_BYTES
            || maximum_visible_bytes == 0
            || maximum_visible_bytes > maximum_response_bytes
            || !(1..=MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS).contains(&maximum_output_items)
            || !(1..=MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS).contains(&maximum_content_items)
            || maximum_request_timeout <= Duration::ZERO
            || maximum_request_timeout > MAXIMUM_BACKGROUND_RETRIEVAL_TIMEOUT
            || maximum_principal_age <= Duration::ZERO
            || maximum_principal_age > MAXIMUM_BACKGROUND_PRINCIPAL_AGE
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background retrieval limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_response_bytes,
            maximum_visible_bytes,
            maximum_output_items,
            maximum_content_items,
            maximum_request_timeout,
            maximum_principal_age,
        })
    }
}

impl Default for AiOpenAiBackgroundRetrievalLimits {
    fn default() -> Self {
        Self {
            maximum_response_bytes: MAXIMUM_BACKGROUND_RETRIEVAL_BYTES,
            maximum_visible_bytes: MAXIMUM_BACKGROUND_RETRIEVAL_BYTES,
            maximum_output_items: MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS,
            maximum_content_items: MAXIMUM_BACKGROUND_RETRIEVAL_ITEMS,
            maximum_request_timeout: Duration::seconds(30),
            maximum_principal_age: Duration::minutes(5),
        }
    }
}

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
    pub(super) submission_id: Uuid,
    pub(super) submission_key: String,
    pub(super) session_id: crate::AiSessionId,
    pub(super) run_id: AiRunId,
    pub(super) attempt_id: Uuid,
    pub(super) original_lease_generation: i64,
    pub(super) principal_reference: PrincipalReference,
    pub(super) worker_id: String,
    pub(super) reconciliation_generation: i64,
    pub(super) reconciliation_lease_expires_at: OffsetDateTime,
    pub(super) row_version: i64,
    pub(super) retry_count: u32,
    pub(super) reconciliation_deadline: OffsetDateTime,
    pub(super) provider_profile_id: String,
    pub(super) provider_model: String,
    pub(super) maximum_output_tokens: u64,
    pub(super) provider_store: bool,
    pub(super) provider_response_id: String,
    pub(super) provider_created_at: i64,
    pub(super) request_hash: String,
    pub(super) budget_reservation_id: AiBudgetReservationId,
    pub(super) original_egress_decision_id: Uuid,
    pub(super) original_egress_manifest_hash: String,
    pub(super) original_egress_destination: String,
    pub(super) original_maximum_classification: DataClassification,
    pub(super) retrieval_egress_decision_id: Option<Uuid>,
    pub(super) scope_kind: String,
    pub(super) scope_id: String,
    pub(super) tenant_id: Option<String>,
    pub(super) matched_receipt: Option<MatchedBackgroundReceipt>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct MatchedBackgroundReceipt {
    pub(super) id: Uuid,
    pub(super) provider_kind: String,
    pub(super) provider_event_kind: String,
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

/// In-memory normalized result bound to one durable retrieval generation.
///
/// This value may contain protected visible provider output. It is not a
/// terminal persistence or run-completion proof. The claim remains
/// `reconciling`; if no future terminal service consumes it, its lease expires
/// and a higher generation may retrieve again.
#[derive(Clone)]
pub struct AiOpenAiBackgroundRetrievalObservation {
    pub(super) claim: AiOpenAiBackgroundReconciliationClaim,
    pub(super) observation: ProviderBackgroundObservation,
}

/// Durable result of consuming one terminal OpenAI background observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiOpenAiBackgroundTerminalOutcome {
    /// Usage, protected assistant output, receipt, attempt, submission, and run
    /// completion committed atomically.
    Completed {
        /// Deterministic assistant message and output-checkpoint identifier.
        message_id: Uuid,
    },
    /// Authoritative provider failure and usage committed without output.
    Failed,
    /// Authoritative provider cancellation and usage committed without output.
    Cancelled,
    /// Conflicting terminal evidence was closed for operator recovery.
    RecoveryRequired,
    /// The exact terminal graph was already durable.
    AlreadyReconciled,
}

/// Classified result of one fixed-destination background retrieval attempt.
#[non_exhaustive]
pub enum AiOpenAiBackgroundRetrievalAttempt {
    /// A bounded reviewed provider observation is available.
    Observed(AiOpenAiBackgroundRetrievalObservation),
    /// Transport or provider availability failed and may be retried under
    /// bounded backoff.
    Retryable(AiOpenAiBackgroundRetrievalFailure),
    /// The provider response could not be interpreted safely and requires
    /// operator recovery without automatic retrieval replay.
    RecoveryRequired(AiOpenAiBackgroundRetrievalFailure),
}

impl std::fmt::Debug for AiOpenAiBackgroundRetrievalAttempt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Observed(observation) => formatter
                .debug_struct("Observed")
                .field(
                    "reconciliation_generation",
                    &observation.claim.reconciliation_generation,
                )
                .field("status", &observation.status())
                .field("provider_output", &"[REDACTED]")
                .finish(),
            Self::Retryable(failure) => formatter.debug_tuple("Retryable").field(failure).finish(),
            Self::RecoveryRequired(failure) => formatter
                .debug_tuple("RecoveryRequired")
                .field(failure)
                .finish(),
        }
    }
}

/// Redacted failure proof retaining the exact retrieval generation.
///
/// Fields are private so callers cannot manufacture a release or recovery
/// transition for another submission.
#[derive(Clone)]
pub struct AiOpenAiBackgroundRetrievalFailure {
    pub(super) claim: AiOpenAiBackgroundReconciliationClaim,
    pub(super) disposition: BackgroundRetrievalFailureDisposition,
    pub(super) safe_error_code: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackgroundRetrievalFailureDisposition {
    Retryable,
    RecoveryRequired,
}

impl AiOpenAiBackgroundRetrievalFailure {
    /// Stable redacted failure classification.
    pub const fn safe_error_code(&self) -> &'static str {
        self.safe_error_code
    }
}

impl std::fmt::Debug for AiOpenAiBackgroundRetrievalFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiOpenAiBackgroundRetrievalFailure")
            .field(
                "reconciliation_generation",
                &self.claim.reconciliation_generation,
            )
            .field("disposition", &self.disposition)
            .field("safe_error_code", &self.safe_error_code)
            .field("provider_reference", &"[REDACTED]")
            .finish()
    }
}

impl AiOpenAiBackgroundRetrievalObservation {
    /// Exact reviewed provider status.
    pub const fn status(&self) -> crate::ProviderBackgroundStatus {
        self.observation.status()
    }

    /// Bounded visible completed-response events.
    ///
    /// This content remains protected backend data and has not passed the
    /// fenced terminal persistence boundary.
    pub fn events(&self) -> &[crate::ProviderEvent] {
        self.observation.events()
    }

    /// Authoritative terminal provider usage, when present.
    pub const fn usage(&self) -> Option<crate::ProviderBackgroundUsage> {
        self.observation.usage()
    }

    /// Reconciliation generation that authorized this retrieval attempt.
    pub const fn reconciliation_generation(&self) -> i64 {
        self.claim.reconciliation_generation
    }
}

impl std::fmt::Debug for AiOpenAiBackgroundRetrievalObservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiOpenAiBackgroundRetrievalObservation")
            .field(
                "reconciliation_generation",
                &self.claim.reconciliation_generation,
            )
            .field("status", &self.observation.status())
            .field("event_count", &self.observation.events().len())
            .field("visible_content", &"[REDACTED]")
            .field("usage", &self.observation.usage())
            .finish()
    }
}
