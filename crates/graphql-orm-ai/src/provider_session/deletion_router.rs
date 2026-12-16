//! Deletion routing for a runtime with several stateful adapters.

use std::sync::Arc;

use async_trait::async_trait;

use crate::provider::ProviderAdapterMap;
use crate::{AiError, ProviderAdapterId, ProviderError};

use super::{
    AiProviderSessionAbsenceProof, AiProviderSessionDeletionRequest,
    AiProviderSessionDeletionService,
};

/// Sends each retained-session deletion to the service of its own adapter.
///
/// A cleanup worker and a static-offering reset take one
/// [`AiProviderSessionDeletionService`]. A deployment that registers several
/// stateful adapters installs this router there, with one service for each
/// adapter. The adapter is resolved from the provider kind and profile ID that
/// the durable binding recorded, with the same rule as
/// [`crate::AiRuntime::provider_adapter`].
///
/// A binding whose adapter has no service is refused with
/// [`ProviderError::UnknownAdapter`]. No other service is asked, so the
/// binding keeps its cleanup state until the right service is installed.
#[derive(Default)]
pub struct AiProviderSessionDeletionRouter {
    services: ProviderAdapterMap<Arc<dyn AiProviderSessionDeletionService>>,
}

impl AiProviderSessionDeletionRouter {
    /// Creates a router without services. It refuses every request.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the deletion service of one adapter.
    ///
    /// Use the identity that the adapter itself reports through
    /// [`crate::AiProvider::adapter_id`].
    ///
    /// # Errors
    ///
    /// Refuses a second service for the same identity, and a kind-wide service
    /// beside a profile-bound service of the same kind.
    pub fn with_service(
        mut self,
        adapter: ProviderAdapterId,
        service: Arc<dyn AiProviderSessionDeletionService>,
    ) -> Result<Self, AiError> {
        self.services.insert(adapter, service)?;
        Ok(self)
    }
}

impl std::fmt::Debug for AiProviderSessionDeletionRouter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_list()
            .entries(self.services.iter().map(|(adapter, _)| adapter))
            .finish()
    }
}

#[async_trait]
impl AiProviderSessionDeletionService for AiProviderSessionDeletionRouter {
    async fn delete_or_confirm_absent(
        &self,
        request: &AiProviderSessionDeletionRequest,
    ) -> Result<AiProviderSessionAbsenceProof, ProviderError> {
        let descriptor = request.claim().descriptor();
        let (_, service) = self
            .services
            .resolve(descriptor.provider_kind(), descriptor.provider_profile_id())
            .ok_or(ProviderError::UnknownAdapter)?;
        service.delete_or_confirm_absent(request).await
    }
}
