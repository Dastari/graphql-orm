//! [`AiProvider`] trait implementation and dispatch preflight for
//! [`OpenAiProvider`].

use async_trait::async_trait;

use super::super::config::ResponsesFlavor;
use super::OpenAiProvider;
use crate::{
    AiProvider, ModelRequest, ProviderCapabilities, ProviderError, ProviderEventStream,
    ProviderKind, ProviderRequestContext,
};
#[cfg(feature = "provider-openai-core")]
use crate::{
    ProviderBackgroundBinding, ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderBackgroundSubmission,
};

#[async_trait]
impl AiProvider for OpenAiProvider {
    fn provider_kind(&self) -> ProviderKind {
        self.provider_kind.clone()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities.clone()
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&self.provider_kind, request)?;
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(binding) = &self.compatible_binding
            && !context.permits_profile_destination_retention(
                &self.provider_kind,
                request,
                &binding.profile_id,
                &binding.destination,
                &binding.retention,
            )
        {
            return Err(ProviderError::EgressDenied);
        }
        if self.flavor != ResponsesFlavor::Compatible
            && self.config.store_responses
            && !context.permits_retained_response(&self.provider_kind, request)
        {
            return Err(ProviderError::EgressDenied);
        }
        self.request_body(request, context)?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        crate::providers::http::sensitive_bearer_secret(&secret)?;
        Ok(())
    }

    #[cfg(feature = "provider-openai-core")]
    async fn submit_background(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        self.submit_background_inner(dispatch, context, binding)
            .await
    }

    #[cfg(feature = "provider-openai-core")]
    async fn retrieve_background(
        &self,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        self.retrieve_background_inner(binding, context).await
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.stream_inner(dispatch, context).await
    }
}
