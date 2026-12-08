use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    AiProvider, ProviderCapabilities, ProviderError, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

use super::driver::AiLocalHarnessDriver;
use super::registry::AiLocalHarnessRegistry;
use super::validation::validate_registered_request;

/// `AiProvider` adapter for immutable installed-harness registrations.
///
/// The adapter selects only a deployment-registered logical model and validates
/// the ordinary exact egress and atomic budget context as
/// [`ProviderKind::LocalHarness`] before any process launch. It passes no
/// principal, bearer credential, provider key, endpoint, executable, argument,
/// or environment choice from model input to the driver.
pub struct AiLocalHarnessProvider {
    registry: AiLocalHarnessRegistry,
    driver: Arc<dyn AiLocalHarnessDriver>,
}

impl std::fmt::Debug for AiLocalHarnessProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiLocalHarnessProvider")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

impl AiLocalHarnessProvider {
    /// Creates a provider over a frozen deployment registry and safe driver.
    pub fn new(registry: AiLocalHarnessRegistry, driver: Arc<dyn AiLocalHarnessDriver>) -> Self {
        Self { registry, driver }
    }
}

#[async_trait]
impl AiProvider for AiLocalHarnessProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::LocalHarness
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.registry.capabilities().clone()
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        // Everything is validated against the handle-only request. For a
        // registration that opted in to resolved delivery, the dispatch
        // value, which alone holds what the request's entity references
        // resolved to, is moved to the driver unsplit: the driver either
        // consumes it in its one write to the harness process or, by default,
        // discards it and sends the unavailable marker.
        context.validate_request(&ProviderKind::LocalHarness, dispatch.request())?;
        let registration = self
            .registry
            .registration(&dispatch.request().model)
            .ok_or(ProviderError::Unsupported)?;
        validate_registered_request(&registration, dispatch.request())?;
        if registration.resolved_entity_reference_delivery().is_none() {
            // Not opted in: the driver is given a plain request with markers
            // and never sees the dispatch value.
            return self
                .driver
                .stream(registration, dispatch.into_unavailable_request())
                .await;
        }
        self.driver.stream_dispatch(registration, dispatch).await
    }
}
