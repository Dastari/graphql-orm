//! Authorized execution of one loaded capability.

use time::OffsetDateTime;

use super::continuation::{ContinuationChain, ContinuedPage, REDACTED_CURSOR};
use crate::{AiCapabilityKind, AiToolId};

/// Authorized broker execution of one exact previously loaded capability.
///
/// Construction proves that the loaded binding is unexpired, still bound to
/// this run/attempt/lease/provider session, still matches the current index,
/// and still passes current host policy. Ordinary resolver authorization is
/// still applied by [`crate::AiRuntime::execute_query_capability`].
///
/// Its `Debug` output redacts the server-held cursor of a continued page.
#[derive(Clone)]
pub struct AiCapabilityExecution {
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    /// Model-facing contract of the resolved root.
    pub(super) contract_fingerprint: String,
    pub(super) audit_reference: String,
    pub(super) plan: serde_json::Value,
    pub(super) operation_name: String,
    pub(super) loaded_expires_at: OffsetDateTime,
    /// Budget of the continuation chain this execution belongs to, created
    /// with the first page; `None` for a reviewed static tool.
    pub(super) chain: Option<ContinuationChain>,
    /// Server-held state of a continued page.
    pub(super) continued: Option<ContinuedPage>,
}

impl std::fmt::Debug for AiCapabilityExecution {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCapabilityExecution")
            .field("capability_id", &self.capability_id)
            .field("capability_kind", &self.capability_kind)
            .field("capability_fingerprint", &self.capability_fingerprint)
            .field("audit_reference", &self.audit_reference)
            .field("plan", &self.plan)
            .field("operation_name", &self.operation_name)
            .field("loaded_expires_at", &self.loaded_expires_at)
            .field(
                "continued",
                &self
                    .continued
                    .as_ref()
                    .map(|continued| (REDACTED_CURSOR, continued.page)),
            )
            .finish()
    }
}

impl AiCapabilityExecution {
    /// Exact capability to execute.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Capability family to execute: a generated query, or a reviewed static
    /// tool the run admitted to the broker.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact capability fingerprint proven at load and re-proven at execution.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Opaque non-authoritative audit reference of the loaded binding.
    pub fn audit_reference(&self) -> &str {
        &self.audit_reference
    }

    /// Closed compact plan handed to the authoritative capability compiler.
    ///
    /// For a reviewed static tool this is the tool's argument object, which
    /// the registered argument schema validates before the resolver runs.
    pub const fn plan(&self) -> &serde_json::Value {
        &self.plan
    }

    /// Consumes the execution and returns the closed compact plan, or the
    /// argument object of a reviewed static tool.
    pub fn into_plan(self) -> serde_json::Value {
        self.plan
    }

    /// Public name of the executed root.
    pub fn operation_name(&self) -> &str {
        &self.operation_name
    }

    /// Server-held keyset cursor of the page this execution continues, or
    /// `None` for a first page.
    ///
    /// The cursor is resolver state and must never reach the model. Pass it
    /// to [`crate::AiRuntime::execute_query_capability_page`].
    pub fn continuation_cursor(&self) -> Option<&str> {
        self.continued
            .as_ref()
            .map(|continued| continued.cursor.as_str())
    }

    /// Whether [`AiCapabilityDiscoveryBroker::continuation_admission`](super::AiCapabilityDiscoveryBroker::continuation_admission)
    /// refused this continued page before it reached the executor.
    pub fn continuation_refused(&self) -> bool {
        self.continued.as_ref().is_some_and(|continued| {
            continued
                .released
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }

    /// One-based page number of this execution in its continuation chain.
    pub fn page_number(&self) -> u16 {
        self.continued
            .as_ref()
            .map_or(1, |continued| continued.page)
    }

    /// Whether this execution resolves a consequential capability: a
    /// generated mutation.
    ///
    /// A consequential resolution is never executed by the broker. The
    /// classified coordinator classifies and rule-checks the resolved
    /// capability, then requests approval or runs it exactly as it would the
    /// direct definition. Every other coordinator refuses it.
    pub const fn is_consequential(&self) -> bool {
        matches!(self.capability_kind, AiCapabilityKind::GeneratedMutation)
    }

    /// Whether this execution resolves a generated subscription: a durable
    /// wait.
    ///
    /// A subscription resolution is never executed by the broker. Only
    /// [`crate::OrmAiSubscriptionWaitService::register_wait`] turns it into
    /// a wait, after classifying the resolved subscription by its own
    /// fingerprint. Both coordinators' read paths refuse it.
    pub const fn is_subscription_wait(&self) -> bool {
        matches!(
            self.capability_kind,
            AiCapabilityKind::GeneratedSubscription
        )
    }
}
