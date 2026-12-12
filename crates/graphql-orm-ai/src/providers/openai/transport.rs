//! Responses endpoints, HTTP client construction, header and status handling.

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use crate::{AiProviderDnsResolver, ProviderError};

#[cfg(feature = "provider-openai-core")]
pub(super) const OPENAI_RESPONSES_ENDPOINT: &str = "https://api.openai.com/v1/responses";
#[cfg(feature = "provider-openai-core")]
pub(super) const OPENAI_FILES_ENDPOINT: &str = "https://api.openai.com/v1/files";
#[cfg(feature = "provider-xai-core")]
pub(super) const XAI_RESPONSES_ENDPOINT: &str = "https://api.x.ai/v1/responses";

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
pub(super) fn valid_provider_identifier(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix)
        && (prefix.len() + 1..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn openai_client(
    timeout: Duration,
    endpoint: &str,
    proxy: super::super::http::ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
) -> Result<reqwest::Client, ProviderError> {
    let endpoint = url::Url::parse(endpoint).ok();
    super::super::http::provider_client("OpenAI", timeout, endpoint.as_ref(), proxy, dns_resolver)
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
