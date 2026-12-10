use serde::{Deserialize, Serialize};
use serde_json::json;

use super::schema::{
    MAXIMUM_DISPLAY_METADATA_BYTES, descriptor_fingerprint, serialized_len, validate_schema,
    validate_schema_version,
};
use crate::AiError;

/// Stable lower-case identifier for a logical UI intent type.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AiUiIntentTypeId(String);

impl AiUiIntentTypeId {
    /// Parses a bounded lower-case namespaced intent type.
    ///
    /// # Errors
    ///
    /// Returns an error when the value is empty, longer than 200 bytes, or
    /// contains characters outside lower-case ASCII letters, digits, dots,
    /// dashes, and underscores.
    pub fn parse(value: impl Into<String>) -> Result<Self, AiError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 200
            || !value.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'-' | b'_')
            })
        {
            return Err(AiError::InvalidConfiguration(
                "UI intent type IDs must be bounded lower-case ASCII names".to_owned(),
            ));
        }
        Ok(Self(value))
    }

    /// Returns the stable type identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Exact immutable binding to one registered UI-intent descriptor.
///
/// A binding identifies a schema but grants no permission to emit, deliver,
/// render, or execute the intent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiUiIntentTypeBinding {
    /// Registered logical type.
    pub intent_type: AiUiIntentTypeId,
    /// SHA-256 fingerprint of the descriptor's security-relevant contract.
    pub descriptor_fingerprint: String,
}

/// Host-registered logical UI-intent payload contract.
///
/// Descriptors contain no route, URL, component, callback, or executable
/// frontend code. The fingerprint binds the type, schema version, schema, and
/// maximum payload size. Display metadata is safe presentation-only data and
/// is deliberately outside the security fingerprint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiUiIntentTypeDescriptor {
    /// Stable logical intent type.
    pub id: AiUiIntentTypeId,
    /// Immutable application-defined schema version.
    pub schema_version: String,
    /// JSON Schema 2020-12 payload contract.
    pub schema: serde_json::Value,
    /// Safe presentation hints; never route or executable code.
    pub display_metadata: serde_json::Value,
    /// Maximum serialized payload bytes.
    pub maximum_payload_bytes: u64,
    /// Exact descriptor fingerprint.
    pub fingerprint: String,
}

impl AiUiIntentTypeDescriptor {
    /// Creates and validates an intent descriptor.
    ///
    /// # Errors
    ///
    /// Returns an error unless the ID and version are valid, the schema
    /// explicitly declares JSON Schema 2020-12, the schema compiles, and its
    /// serialized representation is bounded.
    pub fn new(
        id: impl Into<String>,
        schema_version: impl Into<String>,
        schema: serde_json::Value,
    ) -> Result<Self, AiError> {
        let id = AiUiIntentTypeId::parse(id)?;
        let schema_version = schema_version.into();
        validate_schema_version(&schema_version)?;
        validate_schema(&schema)?;
        let mut descriptor = Self {
            id,
            schema_version,
            schema,
            display_metadata: json!({}),
            maximum_payload_bytes: 64 * 1024,
            fingerprint: String::new(),
        };
        descriptor.refresh_fingerprint()?;
        Ok(descriptor)
    }

    /// Sets bounded safe presentation metadata.
    ///
    /// # Errors
    ///
    /// Returns an error when metadata is not an object or exceeds 64 KiB.
    pub fn with_display_metadata(
        mut self,
        display_metadata: serde_json::Value,
    ) -> Result<Self, AiError> {
        if !display_metadata.is_object()
            || serialized_len(&display_metadata)? > MAXIMUM_DISPLAY_METADATA_BYTES
        {
            return Err(AiError::InvalidConfiguration(
                "UI intent display metadata is invalid".to_owned(),
            ));
        }
        self.display_metadata = display_metadata;
        Ok(self)
    }

    /// Sets a hard payload limit and refreshes the exact fingerprint.
    ///
    /// # Errors
    ///
    /// Returns an error unless the limit is between 1 byte and 1 MiB.
    pub fn with_maximum_payload_bytes(mut self, maximum: u64) -> Result<Self, AiError> {
        if !(1..=1024 * 1024).contains(&maximum) {
            return Err(AiError::InvalidConfiguration(
                "UI intent payload limit is invalid".to_owned(),
            ));
        }
        self.maximum_payload_bytes = maximum;
        self.refresh_fingerprint()?;
        Ok(self)
    }

    /// Returns an exact binding suitable for an immutable skill version.
    pub fn binding(&self) -> AiUiIntentTypeBinding {
        AiUiIntentTypeBinding {
            intent_type: self.id.clone(),
            descriptor_fingerprint: self.fingerprint.clone(),
        }
    }

    pub(super) fn validate_integrity(&self) -> Result<(), AiError> {
        validate_schema_version(&self.schema_version)?;
        validate_schema(&self.schema)?;
        if !(1..=1024 * 1024).contains(&self.maximum_payload_bytes)
            || !self.display_metadata.is_object()
            || serialized_len(&self.display_metadata)? > MAXIMUM_DISPLAY_METADATA_BYTES
            || self.fingerprint != descriptor_fingerprint(self)?
        {
            return Err(AiError::InvalidConfiguration(
                "UI intent descriptor integrity check failed".to_owned(),
            ));
        }
        Ok(())
    }

    fn refresh_fingerprint(&mut self) -> Result<(), AiError> {
        self.fingerprint = descriptor_fingerprint(self)?;
        Ok(())
    }
}
