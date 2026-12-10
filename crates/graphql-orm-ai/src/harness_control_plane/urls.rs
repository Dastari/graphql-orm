use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::AiError;
use crate::harness_text::is_control_or_format;

use super::limits::MAX_AI_HARNESS_URL_BYTES;

/// Validated URL accepted for browser-based harness authentication flows.
///
/// Permits `https://` URLs with a host and no userinfo, or `http://` URLs
/// strictly targeting loopback callback hosts (`127.0.0.1`, `[::1]`, or
/// `localhost`) with no userinfo. Any other scheme, non-loopback `http://`,
/// userinfo component, control character, or non-absolute URL is refused.
///
/// This type proves URL shape only; hosts remain responsible for outbound
/// network policy and OAuth state/PKCE verification.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessAuthUrl(String);

impl AiHarnessAuthUrl {
    /// Parses and validates a browser authentication URL.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for non-absolute URLs, userinfo
    /// components, non-`https` schemes other than loopback `http`, control
    /// characters, or URLs exceeding [`MAX_AI_HARNESS_URL_BYTES`].
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, AiError> {
        let raw = raw.as_ref();
        validate_url_envelope(raw)?;
        let parsed = url::Url::parse(raw)
            .map_err(|_| AiError::InvalidInput("invalid harness auth URL".to_owned()))?;
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.cannot_be_a_base()
            || parsed.host().is_none()
        {
            return Err(AiError::InvalidInput(
                "harness auth URL must be an absolute URL without userinfo".to_owned(),
            ));
        }
        let permitted = match parsed.scheme() {
            "https" => true,
            "http" => is_exact_loopback_callback_host(&parsed),
            _ => false,
        };
        if !permitted {
            return Err(AiError::InvalidInput(
                "harness browser auth URL must use https:// or loopback http://".to_owned(),
            ));
        }
        let normalized: String = parsed.into();
        validate_url_envelope(&normalized)?;
        Ok(Self(normalized))
    }

    /// Returns the validated URL string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessAuthUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessAuthUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessAuthUrl {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<AiHarnessAuthUrl> for String {
    fn from(value: AiHarnessAuthUrl) -> Self {
        value.0
    }
}

/// Validated `https://`-only URL accepted for remote device-code verification.
///
/// Refuses plain `http://` (even on loopback), non-`https` schemes, userinfo
/// components, control characters, and non-absolute URLs.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessHttpsUrl(String);

impl AiHarnessHttpsUrl {
    /// Parses and validates an `https://`-only URL.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless the URL is an absolute
    /// `https://` URL with a host, no userinfo, no control characters, and at
    /// most [`MAX_AI_HARNESS_URL_BYTES`] bytes.
    pub fn parse(raw: impl AsRef<str>) -> Result<Self, AiError> {
        let raw = raw.as_ref();
        validate_url_envelope(raw)?;
        let parsed = url::Url::parse(raw)
            .map_err(|_| AiError::InvalidInput("invalid harness https URL".to_owned()))?;
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.cannot_be_a_base()
            || parsed.host().is_none()
        {
            return Err(AiError::InvalidInput(
                "harness device verification URL must be an absolute https:// URL without userinfo"
                    .to_owned(),
            ));
        }
        let normalized: String = parsed.into();
        validate_url_envelope(&normalized)?;
        Ok(Self(normalized))
    }

    /// Returns the validated `https://` URL string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessHttpsUrl {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessHttpsUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessHttpsUrl {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<AiHarnessHttpsUrl> for String {
    fn from(value: AiHarnessHttpsUrl) -> Self {
        value.0
    }
}

fn validate_url_envelope(raw: &str) -> Result<(), AiError> {
    if raw.is_empty()
        || raw.len() > MAX_AI_HARNESS_URL_BYTES
        || raw.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput("invalid harness URL".to_owned()));
    }
    Ok(())
}

fn is_exact_loopback_callback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address == Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(address)) => address == Ipv6Addr::LOCALHOST,
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}
