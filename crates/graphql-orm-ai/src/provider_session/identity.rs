use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AiError, ProviderKind};

const MAXIMUM_CURSOR_BYTES: usize = 64 * 1024;
const MAXIMUM_IDENTIFIER_BYTES: usize = 200;
const MAXIMUM_PROTOCOL_BYTES: usize = 200;

/// Opaque provider-issued resume cursor.
///
/// The cursor is accepted only from a trusted provider adapter. It is not a
/// bearer credential, GraphQL input, model value, log field, or authorization
/// proof. Durable services protect it before persistence and bind the envelope
/// to the exact row, field, and application scope.
#[derive(Clone, PartialEq, Eq)]
pub struct AiProviderSessionCursor {
    kind: String,
    value: String,
}

impl AiProviderSessionCursor {
    /// Creates a bounded provider-specific opaque cursor.
    ///
    /// `kind` is a stable provider-adapter format identifier, not a model-
    /// selected capability. The cursor value may contain printable UTF-8 but
    /// no control characters.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an invalid kind or an empty,
    /// control-bearing, or oversized cursor.
    pub fn new(kind: impl Into<String>, value: impl Into<String>) -> Result<Self, AiError> {
        let cursor = Self {
            kind: kind.into(),
            value: value.into(),
        };
        if !valid_namespaced_identifier(&cursor.kind)
            || cursor.value.is_empty()
            || cursor.value.len() > MAXIMUM_CURSOR_BYTES
            || cursor.value.chars().any(char::is_control)
        {
            return Err(AiError::InvalidInput(
                "invalid provider-session cursor".to_owned(),
            ));
        }
        Ok(cursor)
    }

    /// Stable provider-adapter cursor format.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// Returns the opaque value to the trusted provider adapter.
    ///
    /// Callers must not log, serialize into ordinary telemetry, expose through
    /// GraphQL, or use this value as authority.
    pub fn expose_to_provider_adapter(&self) -> &str {
        &self.value
    }

    pub(crate) fn fingerprint(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"graphql-orm-ai/provider-session-cursor/v1\0");
        digest.update((self.kind.len() as u64).to_be_bytes());
        digest.update(self.kind.as_bytes());
        digest.update((self.value.len() as u64).to_be_bytes());
        digest.update(self.value.as_bytes());
        hex::encode(digest.finalize())
    }

    pub(crate) fn into_parts(self) -> (String, String) {
        (self.kind, self.value)
    }
}

impl fmt::Debug for AiProviderSessionCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiProviderSessionCursor")
            .field("kind", &self.kind)
            .field("value", &"[REDACTED]")
            .field("value_bytes", &self.value.len())
            .finish()
    }
}

/// Exact immutable provider/runtime identity to which a cursor is bound.
///
/// These fields are server-authored deployment facts. Constructing this value
/// validates their shape only; it does not enable provider retention, egress,
/// application tools, or a model route.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProviderSessionDescriptor {
    provider_kind: ProviderKind,
    provider_profile_id: String,
    provider_model: String,
    registration_fingerprint: String,
    protocol_version: String,
    policy_fingerprint: String,
}

impl AiProviderSessionDescriptor {
    /// Creates one exact provider-session identity.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless profile/model/protocol
    /// identifiers are bounded and both fingerprints are lowercase SHA-256.
    pub fn new(
        provider_kind: ProviderKind,
        provider_profile_id: impl Into<String>,
        provider_model: impl Into<String>,
        registration_fingerprint: impl Into<String>,
        protocol_version: impl Into<String>,
        policy_fingerprint: impl Into<String>,
    ) -> Result<Self, AiError> {
        let descriptor = Self {
            provider_kind,
            provider_profile_id: provider_profile_id.into(),
            provider_model: provider_model.into(),
            registration_fingerprint: registration_fingerprint.into(),
            protocol_version: protocol_version.into(),
            policy_fingerprint: policy_fingerprint.into(),
        };
        if !valid_identifier(&descriptor.provider_profile_id)
            || !valid_identifier(&descriptor.provider_model)
            || !crate::valid_sha256(&descriptor.registration_fingerprint)
            || descriptor.protocol_version.is_empty()
            || descriptor.protocol_version.len() > MAXIMUM_PROTOCOL_BYTES
            || descriptor.protocol_version.chars().any(char::is_control)
            || !crate::valid_sha256(&descriptor.policy_fingerprint)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-session descriptor".to_owned(),
            ));
        }
        Ok(descriptor)
    }

    /// Creates a retained-session descriptor whose persisted registration
    /// identity is the complete capability-delivery binding.
    ///
    /// This is the required constructor for sessions that expose application
    /// capabilities. Because the ordinary provider-session row already fences
    /// the registration fingerprint, changing the delivery mode, compact
    /// index, bootstrap tools, projection version, model, reasoning effort, or
    /// underlying registration identity forces an ordinary drain/rebind and
    /// requires no parallel persistence authority.
    ///
    /// # Errors
    ///
    /// Returns an invalid-configuration error when the descriptor or binding
    /// values are malformed.
    pub fn new_with_capability_binding(
        provider_kind: ProviderKind,
        provider_profile_id: impl Into<String>,
        protocol_version: impl Into<String>,
        policy_fingerprint: impl Into<String>,
        capability_binding: &crate::AiProviderCapabilitySessionBinding,
    ) -> Result<Self, AiError> {
        Self::new(
            provider_kind,
            provider_profile_id,
            capability_binding.model(),
            capability_binding.fingerprint(),
            protocol_version,
            policy_fingerprint,
        )
    }

    /// Exact provider family.
    pub fn provider_kind(&self) -> &ProviderKind {
        &self.provider_kind
    }

    /// Exact logical provider profile.
    pub fn provider_profile_id(&self) -> &str {
        &self.provider_profile_id
    }

    /// Exact model/routing key.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Fingerprint of executable, fixed arguments, sandbox, and adapter
    /// registration. Remote adapters use an equivalent immutable deployment
    /// registration fingerprint.
    pub fn registration_fingerprint(&self) -> &str {
        &self.registration_fingerprint
    }

    /// Exact negotiated provider-adapter protocol version.
    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    /// Exact host-authored retention/rule/provider-policy fingerprint.
    pub fn policy_fingerprint(&self) -> &str {
        &self.policy_fingerprint
    }
}

pub(crate) fn provider_kind_value(kind: &ProviderKind) -> Result<String, AiError> {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(AiError::PersistenceFailed)
}

pub(crate) fn parse_provider_kind(value: &str) -> Result<ProviderKind, AiError> {
    serde_json::from_value(serde_json::Value::String(value.to_owned()))
        .map_err(|_| AiError::PersistenceFailed)
}

fn valid_identifier(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAXIMUM_IDENTIFIER_BYTES
        && !value.chars().any(char::is_control)
}

fn valid_namespaced_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_IDENTIFIER_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'.' | b'_' | b'-' | b'/')
        })
}
