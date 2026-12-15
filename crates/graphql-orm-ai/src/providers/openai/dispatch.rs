//! Provider trait dispatch: preparation, streaming, and background transport.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
#[cfg(feature = "provider-openai-core")]
use serde_json::json;

use super::super::sse::SseDecoder;
#[cfg(feature = "provider-openai-core")]
use super::background::{
    bounded_provider_json, normalize_background_response, openai_background_retrieval_http_error,
};
use super::config::ResponsesFlavor;
use super::normalizer::{OpenAiEventNormalizer, OpenAiToolBinding, model_builtin_kind};
use super::provider::OpenAiProvider;
use super::transport::openai_http_error;
#[cfg(feature = "provider-openai-core")]
use super::transport::valid_provider_identifier;
use crate::{
    AiProvider, ModelRequest, OpenAiStrictToolProjection, ProviderCapabilities, ProviderError,
    ProviderEvent, ProviderEventStream, ProviderRequestContext,
};
#[cfg(feature = "provider-openai-core")]
use crate::{
    ModelInputBlock, ProviderBackgroundBinding, ProviderBackgroundObservation,
    ProviderBackgroundRetrievalBinding, ProviderBackgroundRetrievalContext,
    ProviderBackgroundSubmission,
};

pub(super) const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
#[cfg(feature = "provider-openai-core")]
const MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES: usize = 1024 * 1024;

#[async_trait]
impl AiProvider for OpenAiProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(self.provider_kind.clone())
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
        super::super::http::sensitive_bearer_secret(&secret)?;
        Ok(())
    }

    #[cfg(feature = "provider-openai-core")]
    async fn submit_background(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        let (request, references) = dispatch.into_parts();

        if self.flavor != ResponsesFlavor::OpenAi || !self.capabilities.background {
            return Err(ProviderError::Unsupported);
        }
        context.validate_request(&self.provider_kind, &request)?;
        if !context.permits_background_response(
            &self.provider_kind,
            &request,
            binding.provider_profile_id(),
        ) || !request.tools.is_empty()
            || !request.builtin_tools.is_empty()
            || request.maximum_output_tokens.is_none()
            || request.continuation.is_some()
            || request.reasoning_summary.maximum_bytes().is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        {
            return Err(ProviderError::EgressDenied);
        }
        let build_background_body = |refs: &crate::ModelDispatchReferences| {
            let mut body = self.dispatch_body(&request, &context, refs)?;
            body["stream"] = Value::Bool(false);
            body["background"] = Value::Bool(true);
            body["metadata"] = json!({
                "graphql_orm_ai_submission": binding.submission_id().to_string(),
                "graphql_orm_ai_binding": binding.submission_key(),
            });
            Ok(body)
        };
        let prepared = super::super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            &build_background_body,
        )?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = super::super::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        super::super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let body = prepared.finalize_before_send(&request, &build_background_body)?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .json(&body)
            .send()
            .await
            .map_err(|error| super::super::http::classify_transport_error(&error))?;
        if let Some(error) = openai_http_error(response.status()) {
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
        let acknowledgement =
            bounded_provider_json(response, MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES).await?;
        let response_id = acknowledgement
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_provider_identifier(value, "resp_"))
            .ok_or(ProviderError::Rejected)?;
        let status = acknowledgement
            .get("status")
            .and_then(Value::as_str)
            .filter(|value| {
                matches!(
                    *value,
                    "queued" | "in_progress" | "completed" | "failed" | "incomplete" | "cancelled"
                )
            })
            .ok_or(ProviderError::Rejected)?;
        let created_at = acknowledgement
            .get("created_at")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .ok_or(ProviderError::Rejected)?;
        let maximum_output_tokens = request
            .maximum_output_tokens
            .ok_or(ProviderError::Rejected)?;
        let metadata = acknowledgement
            .get("metadata")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if acknowledgement.get("object").and_then(Value::as_str) != Some("response")
            || acknowledgement.get("background").and_then(Value::as_bool) != Some(true)
            || !acknowledgement
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    super::super::http::echoed_model_matches(&request.model, model)
                })
            || acknowledgement
                .get("max_output_tokens")
                .and_then(Value::as_u64)
                != Some(maximum_output_tokens)
            || acknowledgement.get("store").and_then(Value::as_bool)
                != Some(self.config.store_responses)
            || metadata
                .get("graphql_orm_ai_submission")
                .and_then(Value::as_str)
                != Some(binding.submission_id().to_string().as_str())
            || metadata
                .get("graphql_orm_ai_binding")
                .and_then(Value::as_str)
                != Some(binding.submission_key())
        {
            return Err(ProviderError::Rejected);
        }
        Ok(ProviderBackgroundSubmission::new(
            response_id.to_owned(),
            status.to_owned(),
            created_at,
            request.model,
            maximum_output_tokens,
            self.config.store_responses,
        ))
    }

    #[cfg(feature = "provider-openai-core")]
    async fn retrieve_background(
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
        let authorization = super::super::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        let endpoint = format!("{}/{}", self.endpoint, binding.response_id());
        super::super::http::validate_literal_endpoint_str(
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
            .map_err(|error| super::super::http::classify_transport_error(&error))?;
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

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        context.validate_request(&self.provider_kind, &request)?;
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(binding) = &self.compatible_binding
            && !context.permits_profile_destination_retention(
                &self.provider_kind,
                &request,
                &binding.profile_id,
                &binding.destination,
                &binding.retention,
            )
        {
            return Err(ProviderError::EgressDenied);
        }
        if self.flavor != ResponsesFlavor::Compatible
            && self.config.store_responses
            && !context.permits_retained_response(&self.provider_kind, &request)
        {
            return Err(ProviderError::EgressDenied);
        }
        let prepared = super::super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            |refs| self.dispatch_body(&request, &context, refs),
        )?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = super::super::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        super::super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let body = prepared.finalize_before_send(&request, |refs| {
            self.dispatch_body(&request, &context, refs)
        })?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .json(&body)
            .send()
            .await
            .map_err(|error| super::super::http::classify_transport_error(&error))?;
        let status = response.status();
        if let Some(error) = openai_http_error(status) {
            return Err(error);
        }
        if self.flavor == ResponsesFlavor::XAi
            && self.require_xai_zero_data_retention
            && response
                .headers()
                .get("x-zero-data-retention")
                .is_none_or(|value| !value.as_bytes().eq_ignore_ascii_case(b"true"))
        {
            return Err(ProviderError::Rejected);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("text/event-stream"))
        {
            return Err(ProviderError::Rejected);
        }

        let mut bytes = response.bytes_stream();
        let tool_bindings = request
            .tools
            .iter()
            .map(|tool| {
                let projection = (self.flavor == ResponsesFlavor::OpenAi && tool.strict)
                    .then(|| OpenAiStrictToolProjection::compile(&tool.parameters))
                    .transpose()?;
                Ok((
                    tool.provider_name.clone(),
                    OpenAiToolBinding {
                        tool_id: tool.tool_id.clone(),
                        projection,
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
        let allowed_builtin_kinds = request
            .builtin_tools
            .iter()
            .map(model_builtin_kind)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let maximum_reasoning_summary_bytes = request.reasoning_summary.maximum_bytes();
        // A stateless turn never surfaces a provider response reference, so no
        // later turn can continue from provider-retained state.
        let surface_response_id =
            request.continuation_mode != crate::ModelContinuationMode::StatelessReplay;
        let output = async_stream::try_stream! {
            let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
            let mut normalizer = OpenAiEventNormalizer::new(
                request.model,
                request.maximum_output_tokens,
                tool_bindings,
                allowed_builtin_kinds,
                maximum_reasoning_summary_bytes,
            );
            while let Some(chunk) = bytes.next().await {
                let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
                for payload in decoder.push(&chunk)? {
                    let value: Value = serde_json::from_str(&payload)
                        .map_err(|_| ProviderError::Rejected)?;
                    for mut event in normalizer.normalize(&value)? {
                        if !surface_response_id
                            && let ProviderEvent::ResponseStarted { response_id }
                            | ProviderEvent::ResponseCompleted { response_id } = &mut event
                        {
                            *response_id = None;
                        }
                        yield event;
                    }
                }
            }
            decoder.finish()?;
            normalizer.finish()?;
        };
        Ok(Box::pin(output))
    }
}
