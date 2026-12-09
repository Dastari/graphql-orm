//! Streaming Responses API dispatch and SSE event normalization for
//! [`OpenAiProvider`].

use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;

use super::super::config::ResponsesFlavor;
use super::super::constants::MAXIMUM_SSE_EVENT_BYTES;
use super::super::normalizer::{OpenAiEventNormalizer, OpenAiToolBinding};
use super::super::request::model_builtin_kind;
use super::super::transport::openai_http_error;
use super::OpenAiProvider;
use crate::providers::sse::SseDecoder;
use crate::{
    OpenAiStrictToolProjection, ProviderError, ProviderEvent, ProviderEventStream,
    ProviderRequestContext,
};

impl OpenAiProvider {
    pub(super) async fn stream_inner(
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
        let prepared = crate::providers::http::PreparedHttpBody::encode(
            &request,
            references,
            self.entity_reference_delivery_age,
            |refs| self.dispatch_body(&request, &context, refs),
        )?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = crate::providers::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        crate::providers::http::validate_literal_endpoint_str(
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
            .map_err(|error| crate::providers::http::classify_transport_error(&error))?;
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
