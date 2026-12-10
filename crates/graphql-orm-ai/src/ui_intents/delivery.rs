use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::descriptor::{AiUiIntentTypeBinding, AiUiIntentTypeId};
use crate::{AiError, AiProviderCallResult, AiRunLease};

/// Model-produced logical intent before registry and schema validation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiUiIntentDraft {
    /// Registered logical type.
    pub intent_type: AiUiIntentTypeId,
    /// Project-neutral structured payload.
    pub payload: serde_json::Value,
}

/// Schema- and fingerprint-validated logical frontend suggestion.
///
/// This value proves conformance to one exact registered descriptor. It does
/// not prove the user may access a referenced resource and never authorizes or
/// performs navigation. A frontend must treat it as a suggestion, revalidate
/// current application state, and map the logical type through its own code.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ValidatedAiUiIntent {
    /// Server-assigned suggestion ID.
    pub id: Uuid,
    /// Exact descriptor binding.
    pub binding: AiUiIntentTypeBinding,
    /// Validated structured payload.
    pub payload: serde_json::Value,
}

/// Durable result of one fenced UI-intent suggestion event.
///
/// The returned value proves schema validation and durable event persistence,
/// not resource authorization or frontend navigation permission.
#[derive(Clone, Debug)]
pub struct AiPersistedUiIntent {
    intent: ValidatedAiUiIntent,
    event_sequence: i64,
    lease: AiRunLease,
}

impl AiPersistedUiIntent {
    /// Returns the schema-validated logical suggestion.
    pub fn intent(&self) -> &ValidatedAiUiIntent {
        &self.intent
    }

    /// Returns its durable per-session event sequence.
    pub const fn event_sequence(&self) -> i64 {
        self.event_sequence
    }

    /// Returns the renewed run lease required for the next fenced write.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result and returns the renewed lease.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }

    pub(crate) fn new(intent: ValidatedAiUiIntent, event_sequence: i64, lease: AiRunLease) -> Self {
        Self {
            intent,
            event_sequence,
            lease,
        }
    }
}

/// Fenced backend delivery for an exact provider-produced UI-intent envelope.
///
/// Implementations must parse only the exact visible provider output, validate
/// it against the registered descriptor and binding, reauthorize the current
/// principal, protect the payload, and commit through the current run fence.
#[async_trait]
pub trait AiUiIntentDeliveryService: Send + Sync {
    /// Persists one exact provider-produced logical suggestion.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale/swapped provider result or lease,
    /// unregistered/stale descriptor binding, malformed or schema-invalid
    /// output, denied current authority, unready protection, missing committed
    /// budget proof, stale fence, or persistence failure.
    async fn persist_provider_suggestion(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        binding: &AiUiIntentTypeBinding,
    ) -> Result<AiPersistedUiIntent, AiError>;
}
