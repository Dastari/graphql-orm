use std::fmt;
use std::sync::Arc;

use agql_auth::Clock;
use secrecy::ExposeSecret;

use super::payload::parse_verified_envelope;
use super::signature::verify_signature;
use super::{
    OpenAiVerifiedWebhookEvent, OpenAiWebhookHeaders, OpenAiWebhookVerifierLimits,
    webhook_receipt_identity,
};
use crate::{AiError, AiSecretStore, SecretRef};

const MAXIMUM_PROFILE_ID_BYTES: usize = 200;

/// OpenAI Standard Webhooks verifier using a just-in-time signing secret.
pub struct OpenAiWebhookVerifier {
    provider_profile_id: String,
    webhook_secret: SecretRef,
    secrets: Arc<dyn AiSecretStore>,
    clock: Arc<dyn Clock>,
    limits: OpenAiWebhookVerifierLimits,
}

impl OpenAiWebhookVerifier {
    /// Builds a verifier for one exact logical OpenAI profile.
    ///
    /// The secret is resolved for every verification and is never persisted in
    /// a receipt or returned event.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an invalid profile ID.
    pub fn new(
        provider_profile_id: impl Into<String>,
        webhook_secret: SecretRef,
        secrets: Arc<dyn AiSecretStore>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, AiError> {
        Self::with_limits(
            provider_profile_id,
            webhook_secret,
            secrets,
            clock,
            OpenAiWebhookVerifierLimits::default(),
        )
    }

    /// Builds a verifier with deployment-narrowed verification bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an invalid profile ID.
    pub fn with_limits(
        provider_profile_id: impl Into<String>,
        webhook_secret: SecretRef,
        secrets: Arc<dyn AiSecretStore>,
        clock: Arc<dyn Clock>,
        limits: OpenAiWebhookVerifierLimits,
    ) -> Result<Self, AiError> {
        let provider_profile_id = provider_profile_id.into();
        if !valid_safe_value(&provider_profile_id, MAXIMUM_PROFILE_ID_BYTES) {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI webhook profile".to_owned(),
            ));
        }
        Ok(Self {
            provider_profile_id,
            webhook_secret,
            secrets,
            clock,
            limits,
        })
    }

    /// Verifies and minimally parses one exact raw webhook delivery.
    ///
    /// Verification follows OpenAI's Standard Webhooks contract over
    /// `webhook-id.webhook-timestamp.raw-body`, accepts bounded rotating `v1`
    /// signatures, and rejects stale or future delivery timestamps. The raw
    /// body is neither retained nor returned.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when signature, secret, or timestamp
    /// verification fails. Returns [`AiError::InvalidInput`] for an oversized,
    /// non-UTF-8, malformed, or inconsistent signed event envelope.
    pub async fn verify(
        &self,
        headers: &OpenAiWebhookHeaders,
        raw_body: &[u8],
    ) -> Result<OpenAiVerifiedWebhookEvent, AiError> {
        if raw_body.is_empty() || raw_body.len() > self.limits.maximum_body_bytes() {
            return Err(AiError::InvalidInput(
                "invalid OpenAI webhook body".to_owned(),
            ));
        }
        let body = std::str::from_utf8(raw_body)
            .map_err(|_| AiError::InvalidInput("invalid OpenAI webhook body".to_owned()))?;
        let received_at = self.clock.now().unix_timestamp();
        let delivery_timestamp = headers
            .timestamp
            .parse::<i64>()
            .map_err(|_| AiError::Forbidden)?;
        let tolerance = self.limits.timestamp_tolerance().whole_seconds();
        if received_at.saturating_sub(delivery_timestamp) > tolerance
            || delivery_timestamp.saturating_sub(received_at) > tolerance
        {
            return Err(AiError::Forbidden);
        }

        let secret = self
            .secrets
            .resolve(&self.webhook_secret)
            .await
            .map_err(|_| AiError::Forbidden)?;
        verify_signature(headers, raw_body, secret.expose_secret().as_bytes())?;

        let envelope = parse_verified_envelope(body, received_at, tolerance)?;
        let (receipt_key, receipt_id) =
            webhook_receipt_identity(&self.provider_profile_id, &envelope.provider_event_id);
        Ok(OpenAiVerifiedWebhookEvent {
            provider_profile_id: self.provider_profile_id.clone(),
            provider_event_id: envelope.provider_event_id,
            event_kind: envelope.event_kind,
            provider_response_id: envelope.provider_response_id,
            provider_created_at: envelope.provider_created_at,
            received_at,
            receipt_key,
            receipt_id,
        })
    }
}

impl fmt::Debug for OpenAiWebhookVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiWebhookVerifier")
            .field("provider_profile_id", &"[REDACTED]")
            .field("webhook_secret", &"[REDACTED]")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

fn valid_safe_value(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= maximum
        && value.chars().all(|character| !character.is_control())
}
