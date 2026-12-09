//! Interactive authentication steps, credential prompts, and GraphQL views.

use std::collections::BTreeSet;

use async_graphql::{Enum, SimpleObject};
use serde::{Deserialize, Serialize};

use crate::AiError;
use crate::harness_text::is_control_or_format;

use super::super::{
    AiHarnessAuthUrl, AiHarnessHttpsUrl, MAX_AI_HARNESS_CREDENTIAL_FIELDS,
    MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES, validate_display_text, validate_identifier,
    validate_optional_display_text,
};

/// Discriminator for a GraphQL-projected [`AiHarnessAuthInteractionView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessAuthInteractionKind {
    /// Browser navigation flow (strict `https://` or loopback `http://`).
    Browser,
    /// Device-code verification flow (strict `https://` plus user code).
    DeviceCode,
    /// Write-only credential field prompt.
    Credentials,
    /// Bounded, redacted terminal excerpt when explicitly enabled by the host.
    Terminal,
}

/// Input presentation kind for one interactive credential prompt field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessCredentialFieldKind {
    /// Masked write-only secret value (for example API key or token).
    Secret,
    /// Non-secret metadata value (for example workspace or account label).
    Text,
}

/// Descriptor for one field requested by a [`AiHarnessAuthInteraction::Credentials`]
/// prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessCredentialFieldDescriptor {
    /// Stable field identifier echoed in submissions.
    pub id: String,
    /// Human-readable field label.
    pub label: String,
    /// Whether the UI should mask the field as a secret.
    pub kind: AiHarnessCredentialFieldKind,
    /// Whether the field must be provided.
    pub required: bool,
    /// Optional non-secret placeholder hint.
    pub placeholder: Option<String>,
}

impl AiHarnessCredentialFieldDescriptor {
    /// Validates field identifier and display bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on empty, over-limit, or
    /// control-character fields.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_identifier(&self.id, "credential field id")?;
        validate_display_text(&self.label, "credential field label")?;
        validate_optional_display_text(
            self.placeholder.as_deref(),
            "credential field placeholder",
        )?;
        Ok(())
    }
}

/// Typed, redacted interactive step inside an active harness login flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiHarnessAuthInteraction {
    /// Browser login step validated by [`AiHarnessAuthUrl`] (`https://` or
    /// loopback-only `http://` without userinfo).
    Browser {
        /// Validated authorization URL.
        url: AiHarnessAuthUrl,
        /// Whether the UI must prompt for explicit user confirmation first.
        requires_consent: bool,
        /// Whether the flow accepts a manual OAuth callback submission.
        accepts_callback: bool,
    },
    /// Device-code login step validated by [`AiHarnessHttpsUrl`] (`https://`
    /// only without userinfo).
    DeviceCode {
        /// Validated `https://` verification URL.
        url: AiHarnessHttpsUrl,
        /// Short user-facing verification code (never an access/refresh token).
        user_code: String,
    },
    /// Write-only credential input prompt.
    Credentials {
        /// Bounded list of credential field descriptors.
        fields: Vec<AiHarnessCredentialFieldDescriptor>,
    },
    /// Bounded, redacted terminal excerpt when explicitly enabled by the host.
    Terminal {
        /// Bounded, redacted terminal output excerpt.
        redacted_output_excerpt: String,
        /// Whether older output was truncated to stay within the byte ceiling.
        truncated: bool,
    },
}

impl AiHarnessAuthInteraction {
    /// Validates interaction URLs, field uniqueness, and output ceilings.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on invalid URLs, invalid user code,
    /// empty/duplicate/over-limit credential fields, NUL bytes, or terminal
    /// excerpts exceeding [`MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES`].
    pub fn validate(&self) -> Result<(), AiError> {
        match self {
            Self::Browser { url, .. } => {
                AiHarnessAuthUrl::parse(url.as_str())?;
                Ok(())
            }
            Self::DeviceCode { url, user_code } => {
                AiHarnessHttpsUrl::parse(url.as_str())?;
                if user_code.trim().is_empty()
                    || user_code.len() > 64
                    || user_code.chars().any(is_control_or_format)
                {
                    return Err(AiError::InvalidInput(
                        "invalid AI harness device user code".to_owned(),
                    ));
                }
                Ok(())
            }
            Self::Credentials { fields } => {
                if fields.is_empty() || fields.len() > MAX_AI_HARNESS_CREDENTIAL_FIELDS {
                    return Err(AiError::InvalidInput(
                        "AI harness credential prompt must contain 1..=16 fields".to_owned(),
                    ));
                }
                let mut seen = BTreeSet::new();
                for field in fields {
                    field.validate()?;
                    if !seen.insert(field.id.as_str()) {
                        return Err(AiError::InvalidInput(
                            "duplicate AI harness credential field id".to_owned(),
                        ));
                    }
                }
                Ok(())
            }
            Self::Terminal {
                redacted_output_excerpt,
                truncated: _,
            } => {
                if redacted_output_excerpt.len() > MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES
                    || redacted_output_excerpt
                        .chars()
                        .any(|ch| is_control_or_format(ch) && !matches!(ch, '\n' | '\t'))
                {
                    return Err(AiError::InvalidInput(
                        "invalid AI harness terminal auth excerpt".to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// Projects this interaction into its GraphQL view.
    pub fn to_view(&self) -> AiHarnessAuthInteractionView {
        match self {
            Self::Browser {
                url,
                requires_consent,
                accepts_callback,
            } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::Browser,
                url: Some(url.as_str().to_owned()),
                requires_consent: Some(*requires_consent),
                accepts_callback: Some(*accepts_callback),
                user_code: None,
                fields: Vec::new(),
                redacted_output_excerpt: None,
                truncated: None,
            },
            Self::DeviceCode { url, user_code } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::DeviceCode,
                url: Some(url.as_str().to_owned()),
                requires_consent: None,
                accepts_callback: None,
                user_code: Some(user_code.clone()),
                fields: Vec::new(),
                redacted_output_excerpt: None,
                truncated: None,
            },
            Self::Credentials { fields } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::Credentials,
                url: None,
                requires_consent: None,
                accepts_callback: None,
                user_code: None,
                fields: fields.clone(),
                redacted_output_excerpt: None,
                truncated: None,
            },
            Self::Terminal {
                redacted_output_excerpt,
                truncated,
            } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::Terminal,
                url: None,
                requires_consent: None,
                accepts_callback: None,
                user_code: None,
                fields: Vec::new(),
                redacted_output_excerpt: Some(redacted_output_excerpt.clone()),
                truncated: Some(*truncated),
            },
        }
    }
}

/// GraphQL view of one [`AiHarnessAuthInteraction`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessAuthInteractionView {
    /// Interaction discriminator.
    pub kind: AiHarnessAuthInteractionKind,
    /// Validated authorization or device-verification URL.
    pub url: Option<String>,
    /// Whether the browser interaction requires explicit user consent.
    pub requires_consent: Option<bool>,
    /// Whether the browser interaction accepts manual callback completion.
    pub accepts_callback: Option<bool>,
    /// Short device-code verification code.
    pub user_code: Option<String>,
    /// Credential field descriptors for `CREDENTIALS` prompts.
    pub fields: Vec<AiHarnessCredentialFieldDescriptor>,
    /// Bounded redacted terminal excerpt for `TERMINAL` interactions.
    pub redacted_output_excerpt: Option<String>,
    /// Whether older terminal excerpt bytes were truncated.
    pub truncated: Option<bool>,
}
