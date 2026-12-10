//! OpenAI Responses API bounded background response retrieval.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};

use super::super::config::ResponsesFlavor;
use super::super::provider::OpenAiProvider;
use super::super::transport::{
    bounded_provider_json, openai_background_retrieval_http_error, valid_provider_identifier,
};
use super::normalize_background_response;
use crate::{
    ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderError,
};

impl OpenAiProvider {
    pub(in crate::providers::openai) async fn retrieve_background_inner(
        &self,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        if self.flavor != ResponsesFlavor::OpenAi
            || !self.capabilities.background
            || !context.permits(&self.provider_kind, &binding)
            || !valid_provider_identifier(binding.response_id(), "resp_")
        {
            return Err(ProviderError::EgressDenied);
        }
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = crate::providers::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        let endpoint = format!("{}/{}", self.endpoint, binding.response_id());
        crate::providers::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &endpoint,
            self.config.timeout.min(binding.request_timeout()),
        )
        .await?;
        let response = self
            .client
            .get(endpoint)
            .timeout(binding.request_timeout())
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|error| crate::providers::http::classify_transport_error(&error))?;
        if let Some(error) = openai_background_retrieval_http_error(response.status()) {
            return Err(error);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("application/json"))
        {
            return Err(ProviderError::Rejected);
        }
        let maximum_response_bytes = binding.maximum_response_bytes();
        let response = bounded_provider_json(response, maximum_response_bytes).await?;
        normalize_background_response(&response, &binding)
    }
}
