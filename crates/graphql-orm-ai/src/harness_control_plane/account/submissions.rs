//! Write-only secret submissions for interactive harness login flows.

use std::fmt;

use secrecy::{ExposeSecret, SecretString};

use crate::AiError;

use super::super::{MAX_AI_HARNESS_SECRET_INPUT_BYTES, validate_identifier};

/// Write-only OAuth callback submission wrapped in [`SecretString`].
///
/// The payload is redacted from [`fmt::Debug`] and must never be persisted in
/// the ORM database or echoed in GraphQL responses.
pub struct AiHarnessAuthCallbackSubmission {
    flow_id: String,
    callback_payload: SecretString,
}

impl fmt::Debug for AiHarnessAuthCallbackSubmission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiHarnessAuthCallbackSubmission")
            .field("flow_id", &self.flow_id)
            .field("callback_payload", &"[REDACTED]")
            .finish()
    }
}

impl AiHarnessAuthCallbackSubmission {
    /// Creates a validated write-only callback submission.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `flow_id` is invalid or
    /// `callback_payload` is empty, contains control characters, or exceeds
    /// [`MAX_AI_HARNESS_SECRET_INPUT_BYTES`].
    pub fn new(
        flow_id: impl Into<String>,
        callback_payload: SecretString,
    ) -> Result<Self, AiError> {
        let flow_id = flow_id.into();
        validate_identifier(&flow_id, "auth flow id")?;
        let raw = callback_payload.expose_secret();
        if raw.trim().is_empty()
            || raw.len() > MAX_AI_HARNESS_SECRET_INPUT_BYTES
            || raw.chars().any(char::is_control)
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness auth callback payload".to_owned(),
            ));
        }
        Ok(Self {
            flow_id,
            callback_payload,
        })
    }

    /// Server-minted auth flow identifier.
    pub fn flow_id(&self) -> &str {
        &self.flow_id
    }

    /// Secret callback payload for external OAuth completion only.
    pub fn callback_payload(&self) -> &SecretString {
        &self.callback_payload
    }
}

/// One write-only credential entry wrapped in [`SecretString`].
///
/// Redacted from [`fmt::Debug`] and never persisted in the ORM database.
pub struct AiHarnessAuthCredentialEntry {
    field_id: String,
    value: SecretString,
}

impl fmt::Debug for AiHarnessAuthCredentialEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiHarnessAuthCredentialEntry")
            .field("field_id", &self.field_id)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

impl AiHarnessAuthCredentialEntry {
    /// Creates a validated write-only credential entry.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `field_id` is invalid or `value`
    /// is empty, contains NUL/control characters, or exceeds
    /// [`MAX_AI_HARNESS_SECRET_INPUT_BYTES`].
    pub fn new(field_id: impl Into<String>, value: SecretString) -> Result<Self, AiError> {
        let field_id = field_id.into();
        validate_identifier(&field_id, "credential field id")?;
        let raw = value.expose_secret();
        if raw.is_empty()
            || raw.len() > MAX_AI_HARNESS_SECRET_INPUT_BYTES
            || raw.chars().any(char::is_control)
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness credential value".to_owned(),
            ));
        }
        Ok(Self { field_id, value })
    }

    /// Field identifier matching [`AiHarnessCredentialFieldDescriptor::id`](super::AiHarnessCredentialFieldDescriptor::id).
    pub fn field_id(&self) -> &str {
        &self.field_id
    }

    /// Secret field value for external credential custody only.
    pub fn value(&self) -> &SecretString {
        &self.value
    }
}
