use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
use crate::ProviderBackgroundObservation;
use crate::{ProviderCapabilities, ProviderEvent, ProviderKind};

#[cfg(test)]
use super::types::MockBackgroundRetrievalFailure;
use super::types::MockProvider;

impl MockProvider {
    /// Creates a local mock provider yielding the supplied events in order.
    pub fn new(events: impl Into<Vec<ProviderEvent>>) -> Self {
        Self {
            kind: ProviderKind::OpenAiCompatible,
            capabilities: ProviderCapabilities {
                streaming: true,
                custom_tools: true,
                structured_output: true,
                provider_retained_continuation: true,
                local: true,
                ..ProviderCapabilities::default()
            },
            events: events.into().into(),
            #[cfg(test)]
            event_batches: None,
            #[cfg(test)]
            background_submission: None,
            #[cfg(test)]
            background_delay: None,
            #[cfg(test)]
            background_binding: None,
            #[cfg(test)]
            background_observation: None,
            #[cfg(test)]
            background_retrieval_failure: None,
            #[cfg(test)]
            stream_failure: None,
            #[cfg(test)]
            stateless_native_item_rejected: false,
            #[cfg(test)]
            prepare_failure: None,
            #[cfg(test)]
            provider_session_cursor: None,
            #[cfg(test)]
            provider_session_activations: Arc::new(Mutex::new(Vec::new())),
            #[cfg(test)]
            discarded_provider_sessions: Arc::new(AtomicU64::new(0)),
            request_count: Arc::new(AtomicU64::new(0)),
            #[cfg(test)]
            wire_capture: None,
        }
    }

    /// Changes the provider family exposed by the fixture.
    pub fn with_kind(mut self, kind: ProviderKind) -> Self {
        self.kind = kind;
        self
    }

    /// Changes the declared capabilities exposed by the fixture.
    pub fn with_capabilities(mut self, capabilities: ProviderCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Returns the number of accepted requests without retaining prompt data.
    pub fn request_count(&self) -> u64 {
        self.request_count.load(Ordering::Acquire)
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_event_batches(
        mut self,
        batches: impl IntoIterator<Item = Vec<ProviderEvent>>,
    ) -> Self {
        self.event_batches = Some(Arc::new(Mutex::new(
            batches
                .into_iter()
                .map(Arc::<[ProviderEvent]>::from)
                .collect(),
        )));
        self
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_stream_failure(
        mut self,
        category: crate::AiProviderFailureCategory,
    ) -> Self {
        self.stream_failure = Some(category);
        self
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_stateless_native_item_rejection(mut self) -> Self {
        self.stateless_native_item_rejected = true;
        self
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_prepare_failure(
        mut self,
        category: crate::AiProviderFailureCategory,
    ) -> Self {
        self.prepare_failure = Some(category);
        self
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_provider_session_cursor(
        mut self,
        cursor: crate::AiProviderSessionCursor,
    ) -> Self {
        self.provider_session_cursor = Some(cursor);
        self
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn provider_session_activations(&self) -> Vec<crate::AiProviderSessionActivation> {
        self.provider_session_activations
            .lock()
            .expect("mock provider-session activation lock should remain available")
            .clone()
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn discarded_provider_session_count(&self) -> u64 {
        self.discarded_provider_sessions.load(Ordering::Acquire)
    }

    #[cfg(test)]
    #[cfg_attr(
        not(all(feature = "sqlite", feature = "provider-openai-core")),
        allow(dead_code)
    )]
    pub(crate) fn with_background_submission(
        mut self,
        response_id: impl Into<String>,
        status: impl Into<String>,
        created_at: i64,
    ) -> Self {
        self.background_submission = Some((response_id.into(), status.into(), created_at));
        self
    }

    #[cfg(test)]
    #[cfg_attr(
        not(all(feature = "sqlite", feature = "provider-openai-core")),
        allow(dead_code)
    )]
    pub(crate) fn with_background_delay(mut self, delay: std::time::Duration) -> Self {
        self.background_delay = Some(delay);
        self
    }

    #[cfg(test)]
    #[cfg_attr(
        not(all(feature = "sqlite", feature = "provider-openai-core")),
        allow(dead_code)
    )]
    pub(crate) fn with_background_binding(
        mut self,
        provider_model: impl Into<String>,
        maximum_output_tokens: u64,
        provider_store: bool,
    ) -> Self {
        self.background_binding =
            Some((provider_model.into(), maximum_output_tokens, provider_store));
        self
    }

    #[cfg(test)]
    #[cfg_attr(
        not(all(feature = "sqlite", feature = "provider-openai-core")),
        allow(dead_code)
    )]
    pub(crate) fn with_background_observation(
        mut self,
        observation: ProviderBackgroundObservation,
    ) -> Self {
        self.background_observation = Some(observation);
        self
    }

    #[cfg(test)]
    #[cfg_attr(
        not(all(feature = "sqlite", feature = "provider-openai-core")),
        allow(dead_code)
    )]
    pub(crate) fn with_background_retrieval_failure(
        mut self,
        failure: MockBackgroundRetrievalFailure,
    ) -> Self {
        self.background_retrieval_failure = Some(failure);
        self
    }
}
