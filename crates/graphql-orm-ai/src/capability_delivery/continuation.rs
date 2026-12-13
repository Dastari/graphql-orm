//! Server-held continuation state, chain budgets and handles.

use std::sync::Arc;

use serde_json::json;
use time::OffsetDateTime;

use super::constants::AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES;
use crate::AiToolId;

/// Server-held state of one continued page: the exact query of its first
/// page and the resolver cursor of the next one. Never model-visible, and
/// its `Debug` output redacts the cursor.
#[derive(Clone)]
pub(super) struct BrokerContinuation {
    pub(super) loaded_reference: String,
    pub(super) capability_id: AiToolId,
    /// Model-facing contract of the first page's root.
    pub(super) contract_fingerprint: String,
    pub(super) operation_name: String,
    pub(super) plan: serde_json::Value,
    pub(super) cursor: String,
    pub(super) page: u16,
    pub(super) expires_at: OffsetDateTime,
    pub(super) chain: ContinuationChain,
}

impl std::fmt::Debug for BrokerContinuation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BrokerContinuation")
            .field("loaded_reference", &self.loaded_reference)
            .field("capability_id", &self.capability_id)
            .field("operation_name", &self.operation_name)
            .field("cursor", &REDACTED_CURSOR)
            .field("page", &self.page)
            .field("expires_at", &self.expires_at)
            .field("chain", &self.chain)
            .finish_non_exhaustive()
    }
}

/// Placeholder `Debug` output for a resolver keyset cursor.
pub(super) const REDACTED_CURSOR: &str = "<redacted cursor>";

/// Executions one continuation chain has used, shared by every handle of the
/// chain so reused or concurrent handles draw on one budget of
/// [`AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES`] executions.
#[derive(Clone, Debug)]
pub(super) struct ContinuationChain(pub(super) Arc<std::sync::atomic::AtomicU16>);

impl ContinuationChain {
    pub(super) fn first_page() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicU16::new(1)))
    }

    pub(super) fn exhausted(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
            >= AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES
    }

    /// Reserves one execution, or refuses once the chain's budget is spent.
    pub(super) fn reserve(&self) -> bool {
        self.0
            .fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |used| (used < AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES).then_some(used + 1),
            )
            .is_ok()
    }

    /// Returns one reserved execution that never reached the executor.
    pub(super) fn release(&self) {
        let _ = self.0.fetch_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |used| used.checked_sub(1),
        );
    }
}

/// Server-held state of one continued page an execution carries: the
/// cursor, its page number, the handle and its expiry, and whether the
/// execution's reserved budget was returned on refusal.
#[derive(Clone)]
pub(super) struct ContinuedPage {
    pub(super) cursor: String,
    pub(super) page: u16,
    pub(super) handle: String,
    pub(super) expires_at: OffsetDateTime,
    pub(super) released: Arc<std::sync::atomic::AtomicBool>,
}

/// One model-facing continuation handle of a continued result.
///
/// The handle is an opaque random reference to server-held state in one
/// [`AiCapabilityBrokerSession`](super::AiCapabilityBrokerSession): the exact query of the first page and the
/// resolver cursor of the next one. It carries no cursor, plan or identity
/// and grants nothing by itself. Each continued page rehydrates the
/// principal, re-proves the loaded binding against the current index and
/// host policy, and runs through ordinary resolver authorization and row
/// policy, exactly as a first page does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityContinuation {
    pub(super) handle: String,
    pub(super) expires_in_seconds: i64,
}

impl AiCapabilityContinuation {
    /// Opaque handle the model passes back as `continuation`.
    pub fn handle(&self) -> &str {
        &self.handle
    }

    /// Seconds until the handle and its loaded binding expire.
    pub const fn expires_in_seconds(&self) -> i64 {
        self.expires_in_seconds
    }

    /// Model-facing value of this continuation.
    pub fn to_model_value(&self) -> serde_json::Value {
        json!({
            "handle": self.handle,
            "expiresInSeconds": self.expires_in_seconds,
        })
    }
}
