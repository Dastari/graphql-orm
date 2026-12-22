//! Reservation, dispatch and settlement of one provider turn.

mod live;
mod retention;
mod turn;

use std::sync::{Arc, OnceLock};

use tokio::sync::Mutex;

pub(super) use live::lease_after_delay;
#[cfg(all(test, feature = "sqlite"))]
pub(super) use live::{LiveProviderPoll, next_live_provider_event};
#[cfg(all(test, feature = "sqlite"))]
pub(super) use retention::retain_provider_event;

/// The claimed provider session that one turn runs on.
pub(super) struct TurnProviderSession {
    pub(super) opened: crate::AiOpenedProviderSession,
    /// Shared with the caller, which renews the claim while the turn runs.
    pub(super) claim: Arc<Mutex<crate::AiProviderSessionClaim>>,
    /// Set when the adapter stated that it refused the turn without using the
    /// session, the budget reservation was released, and no tool was called.
    pub(super) unused: Arc<OnceLock<crate::AiProviderUnusedSessionReason>>,
}

impl TurnProviderSession {
    pub(super) fn new(
        opened: crate::AiOpenedProviderSession,
        claim: Arc<Mutex<crate::AiProviderSessionClaim>>,
    ) -> Self {
        Self {
            opened,
            claim,
            unused: Arc::default(),
        }
    }
}
