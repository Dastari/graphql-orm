//! OpenAI Responses API background submission and acknowledgement validation.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::{Value, json};

use super::super::config::ResponsesFlavor;
use super::super::constants::MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES;
use super::super::provider::OpenAiProvider;
use super::super::transport::{
    bounded_provider_json, openai_http_error, valid_provider_identifier,
};
use crate::{
    ModelInputBlock, ProviderBackgroundBinding, ProviderBackgroundSubmission, ProviderError,
    ProviderRequestContext,
};

impl OpenAiProvider {
    pub(in crate::providers::openai) async fn submit_background_inner(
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
        let prepared = crate::providers::http::PreparedHttpBody::encode(
            &request,
            references,
            self.entity_reference_delivery_age,
            &build_background_body,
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
        let body = prepared.finalize_before_send(&request, &build_background_body)?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .json(&body)
            .send()
            .await
            .map_err(|error| crate::providers::http::classify_transport_error(&error))?;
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
                    crate::providers::http::echoed_model_matches(&request.model, model)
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
}
