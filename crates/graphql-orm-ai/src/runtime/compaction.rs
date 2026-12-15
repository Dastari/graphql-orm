//! Context-compaction provider admission and lease-fenced dispatch verification.

use std::sync::Arc;

use crate::{AiError, AiProvider, ModelRequest, ProviderError};

use super::types::AiRuntime;

pub(super) struct CompactionProviderAdmission {
    pub(super) profile_id: String,
    pub(super) resolver: Arc<dyn crate::AiSessionExecutionSelectionResolver>,
}

#[derive(Clone)]
pub(crate) struct CompactionDispatchAdmission {
    pub(crate) provider: Arc<dyn AiProvider>,
    pub(crate) reader: Arc<dyn crate::AiRunExecutionSelectionReader>,
    pub(crate) clock: Arc<dyn agql_auth::Clock>,
    pub(crate) lease: crate::AiRunLease,
    pub(crate) selection: crate::AiSessionExecutionSelection,
}

impl std::fmt::Debug for CompactionDispatchAdmission {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompactionDispatchAdmission")
            .finish_non_exhaustive()
    }
}

impl CompactionDispatchAdmission {
    pub(crate) async fn verify(self, provider: &Arc<dyn AiProvider>) -> Result<(), ProviderError> {
        if !Arc::ptr_eq(provider, &self.provider) {
            return Err(ProviderError::EgressDenied);
        }
        let expires_at = self.lease.lease_expires_at();
        let clock = self.clock;
        self.reader
            .verify_compaction_fence(&self.lease, &self.selection)
            .await
            .map_err(|_| ProviderError::EgressDenied)?;
        if clock.now() >= expires_at {
            return Err(ProviderError::EgressDenied);
        }
        Ok(())
    }
}

impl AiRuntime {
    pub(crate) async fn admit_context_compaction(
        &self,
        principal: &agql_auth::AuthPrincipal,
        selection: &crate::AiSessionExecutionSelection,
        manifest: &crate::AiEgressManifest,
        request: &ModelRequest,
    ) -> Result<Arc<dyn AiProvider>, AiError> {
        let kind = selection.provider_kind();
        let (adapter, provider) = self
            .providers
            .resolve(&kind, selection.profile_id())
            .map_err(|_| AiError::SessionExecutionUnavailable)?;
        let admission = self
            .compaction_admission
            .get(adapter)
            .ok_or(AiError::SessionExecutionUnavailable)?;
        if admission.profile_id != selection.profile_id()
            || manifest.provider_profile_id != selection.profile_id()
            || manifest.provider_kind != kind.as_str()
            || request.model != selection.model()
            || request.reasoning_effort != selection.reasoning_effort()
        {
            return Err(AiError::SessionExecutionUnavailable);
        }
        crate::session_execution::resolve_exact(
            admission.resolver.as_ref(),
            principal,
            &manifest.scope,
            Some(&selection.as_input()),
        )
        .await?;
        let approved = admission
            .resolver
            .compaction_provider(selection)
            .ok_or(AiError::SessionExecutionUnavailable)?;
        if !Arc::ptr_eq(provider, &approved) {
            return Err(AiError::SessionExecutionUnavailable);
        }
        provider
            .capabilities()
            .validate_reasoning_effort(selection.model(), selection.reasoning_effort())
            .map_err(|_| AiError::SessionExecutionUnavailable)?;
        Ok(approved)
    }
}
