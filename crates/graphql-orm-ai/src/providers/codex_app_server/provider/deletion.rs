use std::sync::Arc;

use agql_auth::Clock;
use async_trait::async_trait;

use super::super::registration::AiCodexAppServerRegistration;
use super::super::run_pool::AiCodexAppServerRunPool;
use crate::ProviderError;

/// Bounded deletion/absence adapter for retained Codex app-server threads.
#[derive(Clone)]
pub struct AiCodexAppServerProviderSessionDeletionService {
    registration: Arc<AiCodexAppServerRegistration>,
    pool: AiCodexAppServerRunPool,
    clock: Arc<dyn Clock>,
}

impl AiCodexAppServerProviderSessionDeletionService {
    pub(super) fn new(
        registration: Arc<AiCodexAppServerRegistration>,
        pool: AiCodexAppServerRunPool,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            registration,
            pool,
            clock,
        }
    }
}

impl std::fmt::Debug for AiCodexAppServerProviderSessionDeletionService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerProviderSessionDeletionService")
            .field("registration", &self.registration.identity())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl crate::AiProviderSessionDeletionService for AiCodexAppServerProviderSessionDeletionService {
    async fn delete_or_confirm_absent(
        &self,
        request: &crate::AiProviderSessionDeletionRequest,
    ) -> Result<crate::AiProviderSessionAbsenceProof, ProviderError> {
        let descriptor = request.claim().descriptor();
        if !self.registration.owns_cleanup_namespace(descriptor)
            || request.cursor().kind() != "codex.app_server.thread.v2"
        {
            return Err(ProviderError::Rejected);
        }
        self.pool
            .delete_or_confirm_detached_thread_absent(self.registration.clone(), request.cursor())
            .await?;
        Ok(crate::AiProviderSessionAbsenceProof::for_request(
            request,
            self.clock.now(),
        ))
    }
}
