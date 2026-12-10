use std::fmt;

#[cfg(doc)]
use super::OpenAiWebhookVerifier;
use crate::AiError;

const MAXIMUM_WEBHOOK_ID_BYTES: usize = 200;
const MAXIMUM_SIGNATURE_HEADER_BYTES: usize = 4_096;

/// Bounded raw OpenAI Standard Webhooks headers.
///
/// Construction validates syntax and size only. Authenticity is established
/// later by [`OpenAiWebhookVerifier::verify`], using these exact values and the
/// unparsed request body.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenAiWebhookHeaders {
    pub(super) webhook_id: String,
    pub(super) timestamp: String,
    pub(super) signature: String,
}

impl OpenAiWebhookHeaders {
    /// Creates a bounded header set from the exact HTTP header values.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when a header is empty, oversized,
    /// contains controls, or the timestamp is not an unsigned decimal integer.
    pub fn new(
        webhook_id: impl Into<String>,
        timestamp: impl Into<String>,
        signature: impl Into<String>,
    ) -> Result<Self, AiError> {
        let webhook_id = webhook_id.into();
        let timestamp = timestamp.into();
        let signature = signature.into();
        if !valid_header_value(&webhook_id, MAXIMUM_WEBHOOK_ID_BYTES)
            || !valid_header_value(&timestamp, 20)
            || !timestamp.bytes().all(|byte| byte.is_ascii_digit())
            || !valid_header_value(&signature, MAXIMUM_SIGNATURE_HEADER_BYTES)
        {
            return Err(AiError::InvalidInput(
                "invalid OpenAI webhook headers".to_owned(),
            ));
        }
        Ok(Self {
            webhook_id,
            timestamp,
            signature,
        })
    }
}

impl fmt::Debug for OpenAiWebhookHeaders {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiWebhookHeaders")
            .field("webhook_id", &"[REDACTED]")
            .field("timestamp", &self.timestamp)
            .field("signature", &"[REDACTED]")
            .finish()
    }
}

fn valid_header_value(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .all(|byte| byte.is_ascii() && !byte.is_ascii_control())
}
