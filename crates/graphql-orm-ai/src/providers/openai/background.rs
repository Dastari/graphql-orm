//! OpenAI Responses API background submission, bounded retrieval, and
//! observation normalization.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::{Value, json};

use super::config::ResponsesFlavor;
use super::constants::MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES;
use super::normalizer::{
    normalize_openai_citation, optional_nested_u64, valid_responses_reference,
};
use super::provider::OpenAiProvider;
use super::transport::{
    bounded_provider_json, openai_background_retrieval_http_error, openai_http_error,
    valid_provider_identifier,
};
use crate::{
    ModelInputBlock, ProviderBackgroundBinding, ProviderBackgroundObservation,
    ProviderBackgroundRetrievalBinding, ProviderBackgroundRetrievalContext,
    ProviderBackgroundStatus, ProviderBackgroundSubmission, ProviderBackgroundUsage, ProviderError,
    ProviderEvent, ProviderRequestContext,
};

impl OpenAiProvider {
    pub(super) async fn submit_background_inner(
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

    pub(super) async fn retrieve_background_inner(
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

pub(super) fn normalize_background_response(
    response: &Value,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<ProviderBackgroundObservation, ProviderError> {
    let status = match response.get("status").and_then(Value::as_str) {
        Some("queued") => ProviderBackgroundStatus::Queued,
        Some("in_progress") => ProviderBackgroundStatus::InProgress,
        Some("completed") => ProviderBackgroundStatus::Completed,
        Some("failed") => ProviderBackgroundStatus::Failed,
        Some("incomplete") => ProviderBackgroundStatus::Incomplete,
        Some("cancelled") => ProviderBackgroundStatus::Cancelled,
        _ => return Err(ProviderError::Rejected),
    };
    let metadata = response
        .get("metadata")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if response.get("object").and_then(Value::as_str) != Some("response")
        || response.get("id").and_then(Value::as_str) != Some(binding.response_id())
        || response.get("created_at").and_then(Value::as_i64) != Some(binding.provider_created_at())
        || response.get("background").and_then(Value::as_bool) != Some(true)
        || !response
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| {
                crate::providers::http::echoed_model_matches(binding.provider_model(), model)
            })
        || response.get("max_output_tokens").and_then(Value::as_u64)
            != Some(binding.maximum_output_tokens())
        || response.get("store").and_then(Value::as_bool) != Some(binding.provider_store())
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

    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or(ProviderError::Rejected)?;
    if output.len() > binding.maximum_output_items()
        || (!status.is_terminal() && !output.is_empty())
    {
        return Err(ProviderError::Rejected);
    }
    let normalized_output = if status.is_terminal() {
        normalize_background_output(output, status, binding)?
    } else {
        Vec::new()
    };
    let usage = if status.is_terminal() {
        Some(normalize_background_usage(response, binding)?)
    } else {
        if response.get("usage").is_some_and(|usage| !usage.is_null()) {
            return Err(ProviderError::Rejected);
        }
        None
    };
    let events = if status == ProviderBackgroundStatus::Completed {
        let usage = usage.ok_or(ProviderError::Rejected)?;
        let mut events = Vec::with_capacity(normalized_output.len().saturating_add(3));
        events.push(ProviderEvent::ResponseStarted {
            response_id: Some(binding.response_id().to_owned()),
        });
        events.extend(normalized_output);
        events.push(ProviderEvent::Usage {
            input_tokens: usage.input_tokens(),
            output_tokens: usage.output_tokens(),
            cached_input_tokens: usage.cached_input_tokens(),
        });
        events.push(ProviderEvent::ResponseCompleted {
            response_id: Some(binding.response_id().to_owned()),
        });
        events
    } else {
        Vec::new()
    };
    ProviderBackgroundObservation::new(status, events, usage)
}

fn normalize_background_usage(
    response: &Value,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<ProviderBackgroundUsage, ProviderError> {
    let usage = response
        .get("usage")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let cached_input_tokens = optional_nested_u64(
        response.get("usage").ok_or(ProviderError::Rejected)?,
        &["input_tokens_details", "cached_tokens"],
    )?;
    let reasoning_tokens = optional_nested_u64(
        response.get("usage").ok_or(ProviderError::Rejected)?,
        &["output_tokens_details", "reasoning_tokens"],
    )?;
    if cached_input_tokens > input_tokens
        || output_tokens > binding.maximum_output_tokens()
        || reasoning_tokens > output_tokens
        || input_tokens.checked_add(output_tokens) != Some(total_tokens)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(ProviderBackgroundUsage::new(
        input_tokens,
        output_tokens,
        cached_input_tokens,
    ))
}

fn normalize_background_output(
    output: &[Value],
    status: ProviderBackgroundStatus,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut events = Vec::new();
    let mut visible_bytes = 0_usize;
    let mut content_items = 0_usize;
    for (output_index, item) in output.iter().enumerate() {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if item.get("role").and_then(Value::as_str) != Some("assistant")
                    || item
                        .get("id")
                        .and_then(Value::as_str)
                        .is_none_or(|id| !valid_responses_reference(id))
                {
                    return Err(ProviderError::Rejected);
                }
                let message_status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                if (status == ProviderBackgroundStatus::Completed && message_status != "completed")
                    || (status != ProviderBackgroundStatus::Completed
                        && !matches!(message_status, "in_progress" | "completed" | "incomplete"))
                {
                    return Err(ProviderError::Rejected);
                }
                let output_item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                let output_index =
                    u32::try_from(output_index).map_err(|_| ProviderError::Rejected)?;
                let content = item
                    .get("content")
                    .and_then(Value::as_array)
                    .ok_or(ProviderError::Rejected)?;
                content_items = content_items
                    .checked_add(content.len())
                    .filter(|count| *count <= binding.maximum_content_items())
                    .ok_or(ProviderError::Rejected)?;
                for (content_index, content_item) in content.iter().enumerate() {
                    normalize_background_content_item(
                        content_item,
                        output_item_id,
                        output_index,
                        u32::try_from(content_index).map_err(|_| ProviderError::Rejected)?,
                        binding,
                        &mut visible_bytes,
                        &mut content_items,
                        &mut events,
                    )?;
                }
            }
            Some("reasoning") => {
                if item
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| !valid_responses_reference(id))
                {
                    return Err(ProviderError::Rejected);
                }
                let summaries = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .ok_or(ProviderError::Rejected)?;
                content_items = content_items
                    .checked_add(summaries.len())
                    .filter(|count| *count <= binding.maximum_content_items())
                    .ok_or(ProviderError::Rejected)?;
                for summary in summaries {
                    if summary.get("type").and_then(Value::as_str) != Some("summary_text") {
                        return Err(ProviderError::Rejected);
                    }
                    let text = summary
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or(ProviderError::Rejected)?;
                    record_background_visible_bytes(
                        &mut visible_bytes,
                        text.len(),
                        binding.maximum_visible_bytes(),
                    )?;
                    events.push(ProviderEvent::ReasoningSummaryDelta {
                        text: text.to_owned(),
                    });
                }
            }
            _ => return Err(ProviderError::Rejected),
        }
    }
    Ok(events)
}

#[allow(clippy::too_many_arguments)]
fn normalize_background_content_item(
    item: &Value,
    output_item_id: &str,
    output_index: u32,
    content_index: u32,
    binding: &ProviderBackgroundRetrievalBinding,
    visible_bytes: &mut usize,
    content_items: &mut usize,
    events: &mut Vec<ProviderEvent>,
) -> Result<(), ProviderError> {
    match item.get("type").and_then(Value::as_str) {
        Some("output_text") => {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            record_background_visible_bytes(
                visible_bytes,
                text.len(),
                binding.maximum_visible_bytes(),
            )?;
            events.push(ProviderEvent::TextDelta {
                text: text.to_owned(),
            });
            let annotations = item
                .get("annotations")
                .and_then(Value::as_array)
                .ok_or(ProviderError::Rejected)?;
            *content_items = content_items
                .checked_add(annotations.len())
                .filter(|count| *count <= binding.maximum_content_items())
                .ok_or(ProviderError::Rejected)?;
            for annotation in annotations {
                if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
                    return Err(ProviderError::Rejected);
                }
                let maximum_end =
                    u32::try_from(text.chars().count()).map_err(|_| ProviderError::Rejected)?;
                let citation = normalize_openai_citation(
                    annotation,
                    output_item_id,
                    output_index,
                    content_index,
                    Some(maximum_end),
                )?;
                let citation_bytes = citation
                    .source_url()
                    .len()
                    .checked_add(citation.title().map_or(0, str::len))
                    .ok_or(ProviderError::Rejected)?;
                record_background_visible_bytes(
                    visible_bytes,
                    citation_bytes,
                    binding.maximum_visible_bytes(),
                )?;
                events.push(ProviderEvent::Citation { citation });
            }
            Ok(())
        }
        Some("refusal") => {
            let refusal = item
                .get("refusal")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            record_background_visible_bytes(
                visible_bytes,
                refusal.len(),
                binding.maximum_visible_bytes(),
            )?;
            events.push(ProviderEvent::TextDelta {
                text: refusal.to_owned(),
            });
            Ok(())
        }
        _ => Err(ProviderError::Rejected),
    }
}

fn record_background_visible_bytes(
    total: &mut usize,
    additional: usize,
    maximum: usize,
) -> Result<(), ProviderError> {
    *total = total
        .checked_add(additional)
        .filter(|bytes| *bytes <= maximum)
        .ok_or(ProviderError::Rejected)?;
    Ok(())
}
