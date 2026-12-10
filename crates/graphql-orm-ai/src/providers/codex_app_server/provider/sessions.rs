use super::super::turn_input::AiCodexAppServerTurnInput;
use super::AiCodexAppServerProvider;
use super::adapter::validate_registration_web_search;
use crate::{AiProviderRunBinding, ModelRequest, ProviderError, ProviderKind};

impl AiCodexAppServerProvider {
    pub(super) async fn create_empty_session_inner(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        self.capabilities_inner()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        validate_registration_web_search(&self.registration, request)?;
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.provider_model() != self.registration.logical_model()
            || !self.registration.admits_provider_session_effort(
                descriptor.registration_fingerprint(),
                request.reasoning_effort,
            )
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        let input = if request.tools.is_empty() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(
                request.clone(),
                self.registration.bootstrap_instructions(),
            )?
        } else {
            if !self.registration.experimental_dynamic_tools()
                || !self
                    .pool
                    .supports_launch_profile(self.registration.launch_profile())
            {
                return Err(ProviderError::Unsupported);
            }
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                request.clone(),
                self.registration.bootstrap_instructions(),
            )?
        };
        self.pool
            .create_empty_thread(
                *binding,
                self.registration.clone(),
                input.reasoning_effort(),
                input.tools().to_vec(),
                input.web_search().cloned(),
            )
            .await
    }

    pub(super) async fn discard_empty_session_inner(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.provider_model() != self.registration.logical_model()
            || !self
                .registration
                .admits_provider_session_fingerprint(descriptor.registration_fingerprint())
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        self.pool.discard_empty_thread(*binding, cursor).await
    }
}
