//! Sensitive credential HTTP header helpers for provider adapters.

use crate::ProviderError;

/// Builds a sensitive HTTP header value from a resolved provider credential.
///
/// Refuses empty or whitespace-only secrets and invalid header values with a
/// typed configuration error, and marks the resulting header sensitive so
/// `Debug` formatters redact it.
#[cfg(feature = "provider-anthropic-core")]
pub(crate) fn sensitive_header_secret(
    secret: &secrecy::SecretString,
) -> Result<reqwest::header::HeaderValue, ProviderError> {
    use secrecy::ExposeSecret;

    let raw = secret.expose_secret();
    if raw.trim().is_empty() {
        return Err(ProviderError::InvalidConfiguration(
            "provider credential must not be empty".to_owned(),
        ));
    }
    let mut value = reqwest::header::HeaderValue::from_str(raw).map_err(|_| {
        ProviderError::InvalidConfiguration(
            "provider credential contains invalid header characters".to_owned(),
        )
    })?;
    value.set_sensitive(true);
    Ok(value)
}

/// Builds a sensitive `Authorization: Bearer <secret>` header value from a
/// resolved provider credential.
///
/// Refuses empty or whitespace-only secrets and invalid header values with a
/// typed configuration error, and marks the resulting header sensitive.
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) fn sensitive_bearer_secret(
    secret: &secrecy::SecretString,
) -> Result<reqwest::header::HeaderValue, ProviderError> {
    use secrecy::ExposeSecret;

    let raw = secret.expose_secret();
    if raw.trim().is_empty() {
        return Err(ProviderError::InvalidConfiguration(
            "provider credential must not be empty".to_owned(),
        ));
    }
    let mut value =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {raw}")).map_err(|_| {
            ProviderError::InvalidConfiguration(
                "provider credential contains invalid header characters".to_owned(),
            )
        })?;
    value.set_sensitive(true);
    Ok(value)
}
