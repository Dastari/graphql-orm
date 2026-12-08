//! Detached retained-session deletion adapter for Grok ACP.

use std::sync::Arc;

use agql_auth::Clock;
use async_trait::async_trait;

use super::provider::{AiGrokAcpProvider, rejected, timeout};
use crate::{ProviderError, ProviderKind};

/// Detached cleanup using the same reviewed profile and stable cursor namespace.
/// Successful transport alone is not absence; the process contract must prove it.
pub struct AiGrokAcpDeletionService {
    provider: Arc<AiGrokAcpProvider>,
    clock: Arc<dyn Clock>,
}

impl AiGrokAcpDeletionService {
    pub(super) fn new(provider: Arc<AiGrokAcpProvider>, clock: Arc<dyn Clock>) -> Self {
        Self { provider, clock }
    }
}

#[async_trait]
impl crate::AiProviderSessionDeletionService for AiGrokAcpDeletionService {
    async fn delete_or_confirm_absent(
        &self,
        request: &crate::AiProviderSessionDeletionRequest,
    ) -> Result<crate::AiProviderSessionAbsenceProof, ProviderError> {
        let registration = &self.provider.registration;
        let descriptor = request.claim().descriptor();
        if !self.provider.is_admitted()
            || descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != registration.provider_profile_id()
            || request.cursor().kind() != registration.cursor_kind()
        {
            return Err(rejected());
        }
        let _slot = self
            .provider
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::RateLimited)?;
        let process = tokio::time::timeout(
            self.provider.startup_timeout,
            self.provider.factory.launch(registration.clone()),
        )
        .await
        .map_err(|_| timeout())??;
        tokio::time::timeout(
            self.provider.startup_timeout,
            process.process().delete_session(request.cursor()),
        )
        .await
        .map_err(|_| timeout())??;
        process.terminate();
        Ok(crate::AiProviderSessionAbsenceProof::for_request(
            request,
            self.clock.now(),
        ))
    }
}
