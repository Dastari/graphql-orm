//! Retrieval observations, failures, attempts, and terminal outcomes for OpenAI background execution.

use uuid::Uuid;

use super::claim::AiOpenAiBackgroundReconciliationClaim;
use crate::ProviderBackgroundObservation;

/// In-memory normalized result bound to one durable retrieval generation.
///
/// This value may contain protected visible provider output. It is not a
/// terminal persistence or run-completion proof. The claim remains
/// `reconciling`; if no future terminal service consumes it, its lease expires
/// and a higher generation may retrieve again.
#[derive(Clone)]
pub struct AiOpenAiBackgroundRetrievalObservation {
    pub(in crate::orm_background) claim: AiOpenAiBackgroundReconciliationClaim,
    pub(in crate::orm_background) observation: ProviderBackgroundObservation,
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
    pub(in crate::orm_background) claim: AiOpenAiBackgroundReconciliationClaim,
    pub(in crate::orm_background) disposition: BackgroundRetrievalFailureDisposition,
    pub(in crate::orm_background) safe_error_code: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::orm_background) enum BackgroundRetrievalFailureDisposition {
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
