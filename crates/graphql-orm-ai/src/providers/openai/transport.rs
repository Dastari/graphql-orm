//! HTTP client construction, header validation, bounded JSON parsing, and
//! status classification helpers for the OpenAI Responses API adapter.

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "provider-openai-core")]
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
#[cfg(feature = "provider-openai-core")]
use serde_json::Value;

#[cfg(feature = "provider-openai-core")]
use super::constants::MAXIMUM_FILE_DELETE_RESPONSE_BYTES;
#[cfg(feature = "provider-openai-core")]
use crate::AiError;
use crate::{AiProviderDnsResolver, ProviderError};

pub(super) fn openai_http_error(status: reqwest::StatusCode) -> Option<ProviderError> {
    if status.is_success() {
        None
    } else if status == reqwest::StatusCode::UNAUTHORIZED {
        Some(ProviderError::CredentialUnavailable)
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        Some(ProviderError::RateLimited)
    } else if status.is_server_error() {
        Some(ProviderError::Unavailable)
    } else {
        Some(ProviderError::Rejected)
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) fn openai_background_retrieval_http_error(
    status: reqwest::StatusCode,
) -> Option<ProviderError> {
    if status.is_success() {
        None
    } else if status == reqwest::StatusCode::UNAUTHORIZED {
        Some(ProviderError::CredentialUnavailable)
    } else if status == reqwest::StatusCode::NOT_FOUND
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        Some(if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            ProviderError::RateLimited
        } else {
            ProviderError::Unavailable
        })
    } else {
        Some(ProviderError::Rejected)
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn bounded_provider_json(
    response: reqwest::Response,
    maximum_bytes: usize,
) -> Result<Value, ProviderError> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
        if body.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(ProviderError::Rejected);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ProviderError::Rejected)
}

#[cfg(feature = "provider-openai-core")]
pub(super) fn valid_provider_identifier(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix)
        && (prefix.len() + 1..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(feature = "provider-openai-core")]
pub(super) fn valid_openai_file_id(value: &str) -> bool {
    value.starts_with("file-")
        && (6..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn bounded_json(response: reqwest::Response) -> Result<Value, AiError> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| AiError::ProviderFailed)?;
        if body.len().saturating_add(chunk.len()) > MAXIMUM_FILE_DELETE_RESPONSE_BYTES {
            return Err(AiError::ProviderFailed);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| AiError::ProviderFailed)
}

pub(super) fn openai_client(
    timeout: Duration,
    endpoint: &str,
    proxy: crate::providers::http::ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
) -> Result<reqwest::Client, ProviderError> {
    let endpoint = url::Url::parse(endpoint).ok();
    crate::providers::http::provider_client(
        "OpenAI",
        timeout,
        endpoint.as_ref(),
        proxy,
        dns_resolver,
    )
}

pub(super) fn validate_optional_header(value: Option<&str>) -> Result<(), ProviderError> {
    if let Some(value) = value
        && (value.is_empty() || value.len() > 200 || HeaderValue::from_str(value).is_err())
    {
        return Err(ProviderError::InvalidConfiguration(
            "OpenAI organization/project header is invalid".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn insert_optional_header(
    headers: &mut HeaderMap,
    name: HeaderName,
    value: Option<&str>,
) -> Result<(), ProviderError> {
    if let Some(value) = value {
        let value = HeaderValue::from_str(value).map_err(|_| {
            ProviderError::InvalidConfiguration(
                "OpenAI organization/project header is invalid".to_owned(),
            )
        })?;
        headers.insert(name, value);
    }
    Ok(())
}
