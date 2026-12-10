use serde::{Deserialize, Serialize};

use super::retry::AiRunRetryAdmission;

/// Wire version of the bounded run-failure record carried by terminal run
/// events.
pub const AI_RUN_FAILURE_VERSION: u16 = 1;

/// Bounded, content-free failure record a client may render.
///
/// It mirrors the model-visible safe failure envelope shape and carries only
/// server-owned classification: never a prompt, provider payload, tool
/// argument, stack, or authorization detail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRunFailure {
    /// Stable redacted outcome code, absent when the writer supplied none.
    pub code: Option<String>,
    /// Whether a new run may be authored for the same durable user message.
    pub retryable: bool,
    /// Why retry is or is not admitted.
    pub admission: AiRunRetryAdmission,
}

impl AiRunFailure {
    /// Builds the record for one classified terminal outcome.
    pub fn new(admission: AiRunRetryAdmission, code: Option<String>) -> Self {
        Self {
            code,
            retryable: admission.is_allowed(),
            admission,
        }
    }

    /// Serializes the versioned, content-free record.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "version": AI_RUN_FAILURE_VERSION,
            "ok": false,
            "code": self.code,
            "retryable": self.retryable,
            "admission": self.admission.as_str(),
        })
    }
}
