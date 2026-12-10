#[cfg(test)]
use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

#[cfg(test)]
use crate::ProviderBackgroundObservation;
use crate::{ProviderCapabilities, ProviderEvent, ProviderKind};

#[cfg(test)]
use super::wire_capture::WireCapture;

#[cfg(test)]
pub(super) type MockEventBatches = Arc<Mutex<VecDeque<Arc<[ProviderEvent]>>>>;

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
#[cfg_attr(
    not(all(feature = "sqlite", feature = "provider-openai-core")),
    allow(dead_code)
)]
pub(crate) enum MockBackgroundRetrievalFailure {
    RateLimited,
    Unavailable,
    CredentialUnavailable,
    Rejected,
}

/// Deterministic, network-free provider fixture.
#[derive(Clone, Debug)]
pub struct MockProvider {
    pub(super) kind: ProviderKind,
    pub(super) capabilities: ProviderCapabilities,
    pub(super) events: Arc<[ProviderEvent]>,
    #[cfg(test)]
    pub(super) event_batches: Option<MockEventBatches>,
    #[cfg(test)]
    pub(super) background_submission: Option<(String, String, i64)>,
    #[cfg(test)]
    pub(super) background_delay: Option<std::time::Duration>,
    #[cfg(test)]
    pub(super) background_binding: Option<(String, u64, bool)>,
    #[cfg(test)]
    pub(super) background_observation: Option<ProviderBackgroundObservation>,
    #[cfg(test)]
    pub(super) background_retrieval_failure: Option<MockBackgroundRetrievalFailure>,
    #[cfg(test)]
    pub(super) stream_failure: Option<crate::AiProviderFailureCategory>,
    #[cfg(test)]
    pub(super) stateless_native_item_rejected: bool,
    #[cfg(test)]
    pub(super) prepare_failure: Option<crate::AiProviderFailureCategory>,
    #[cfg(test)]
    pub(super) provider_session_cursor: Option<crate::AiProviderSessionCursor>,
    #[cfg(test)]
    pub(super) provider_session_activations: Arc<Mutex<Vec<crate::AiProviderSessionActivation>>>,
    #[cfg(test)]
    pub(super) discarded_provider_sessions: Arc<AtomicU64>,
    pub(super) request_count: Arc<AtomicU64>,
    #[cfg(test)]
    pub(super) wire_capture: Option<Arc<WireCapture>>,
}
