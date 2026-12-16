use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde_json::Value;

use super::provider::{ANTHROPIC_API_VERSION, AnthropicProvider};
use super::request::dispatch_body;
use super::sse::normalized_stream;
use crate::{
    AiProvider, ModelRequest, ProviderCapabilities, ProviderError, ProviderEventStream,
    ProviderKind, ProviderRequestContext,
};

impl AnthropicProvider {
    #[cfg(test)]
    pub(super) fn request_body(&self, request: &ModelRequest) -> Result<Value, ProviderError> {
        dispatch_body(request, &crate::ModelDispatchReferences::withheld())
    }

    pub(super) fn build_stream_request(
        &self,
        body: &Value,
        secret: &secrecy::SecretString,
    ) -> Result<reqwest::Request, ProviderError> {
        let api_key = super::super::http::sensitive_header_secret(secret)?;
        self.client
            .post(&self.endpoint)
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .json(body)
            .build()
            .map_err(|_| ProviderError::InvalidRequest)
    }
}

#[async_trait]
impl AiProvider for AnthropicProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(ProviderKind::Anthropic)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            capability_delivery_modes: [
                crate::AiCapabilityDeliveryMode::EagerExact,
                crate::AiCapabilityDeliveryMode::ClientDeferred,
                crate::AiCapabilityDeliveryMode::FixedBroker,
            ]
            .into_iter()
            .collect(),
            streaming: true,
            custom_tools: true,
            parallel_tool_calls: true,
            structured_output: true,
            stateless_continuation: true,
            ..ProviderCapabilities::default()
        }
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&ProviderKind::Anthropic, request)?;
        if let Some(destination) = &self.bound_destination
            && !context.permits_destination(&ProviderKind::Anthropic, request, destination)
        {
            return Err(ProviderError::EgressDenied);
        }
        if request.reasoning_summary.maximum_bytes().is_some() {
            return Err(ProviderError::Unsupported);
        }
        dispatch_body(request, &crate::ModelDispatchReferences::withheld())?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        super::super::http::sensitive_header_secret(&secret)?;
        Ok(())
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        context.validate_request(&ProviderKind::Anthropic, &request)?;
        if let Some(destination) = &self.bound_destination
            && !context.permits_destination(&ProviderKind::Anthropic, &request, destination)
        {
            return Err(ProviderError::EgressDenied);
        }
        if request.reasoning_summary.maximum_bytes().is_some() {
            return Err(ProviderError::Unsupported);
        }
        let prepared = super::super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            |refs| dispatch_body(&request, refs),
        )?;
        if let Some(guard) = &self.endpoint_guard {
            guard.recheck()?;
        }
        super::super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let body = prepared.finalize_before_send(&request, |refs| dispatch_body(&request, refs))?;
        let http_request = self.build_stream_request(&body, &secret)?;
        let response = self
            .client
            .execute(http_request)
            .await
            .map_err(|error| super::super::http::classify_transport_error(&error))?;
        if !response.status().is_success() {
            return Err(classify_status(response.status()));
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("text/event-stream"))
        {
            return Err(ProviderError::Rejected);
        }
        let offered_tools = request
            .tools
            .into_iter()
            .map(|tool| (tool.provider_name, tool.tool_id))
            .collect();
        let pinned_snapshot = self.model_snapshots.get(&request.model).cloned();
        Ok(normalized_stream(
            response,
            request.model,
            pinned_snapshot,
            offered_tools,
            request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?,
        ))
    }
}

fn classify_status(status: reqwest::StatusCode) -> ProviderError {
    match status.as_u16() {
        401 | 403 => ProviderError::CredentialUnavailable,
        408 | 425 | 429 => ProviderError::RateLimited,
        500..=599 => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}
