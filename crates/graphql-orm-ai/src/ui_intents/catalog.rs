use std::collections::BTreeMap;

use uuid::Uuid;

use super::delivery::{AiUiIntentDraft, ValidatedAiUiIntent};
use super::descriptor::{AiUiIntentTypeBinding, AiUiIntentTypeDescriptor, AiUiIntentTypeId};
use super::schema::serialized_len;
use crate::AiError;

/// Immutable host registry for logical UI-intent schemas.
///
/// Registering a descriptor is discovery only. It does not enable a skill,
/// grant model egress, authorize a resource, or permit frontend navigation.
#[derive(Clone, Debug, Default)]
pub struct AiUiIntentCatalog {
    descriptors: BTreeMap<AiUiIntentTypeId, AiUiIntentTypeDescriptor>,
}

impl AiUiIntentCatalog {
    /// Creates an empty default-deny catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one immutable descriptor.
    ///
    /// # Errors
    ///
    /// Returns an error for a duplicate type or an invalid/tampered descriptor.
    pub fn register(&mut self, descriptor: AiUiIntentTypeDescriptor) -> Result<(), AiError> {
        descriptor.validate_integrity()?;
        if self.descriptors.contains_key(&descriptor.id) {
            return Err(AiError::AlreadyExists(descriptor.id.as_str().to_owned()));
        }
        self.descriptors.insert(descriptor.id.clone(), descriptor);
        Ok(())
    }

    /// Returns one registered descriptor.
    pub fn descriptor(&self, id: &AiUiIntentTypeId) -> Option<&AiUiIntentTypeDescriptor> {
        self.descriptors.get(id)
    }

    /// Validates one draft against an exact skill/policy binding.
    ///
    /// # Errors
    ///
    /// Returns an error when the type is unregistered, the binding is stale or
    /// swapped, the payload exceeds its limit, or JSON Schema validation fails.
    pub fn validate_bound(
        &self,
        binding: &AiUiIntentTypeBinding,
        draft: AiUiIntentDraft,
    ) -> Result<ValidatedAiUiIntent, AiError> {
        if draft.intent_type != binding.intent_type {
            return Err(AiError::InvalidInput(
                "UI intent type does not match its binding".to_owned(),
            ));
        }
        let descriptor = self
            .descriptors
            .get(&draft.intent_type)
            .ok_or(AiError::NotFound)?;
        descriptor.validate_integrity()?;
        if descriptor.fingerprint != binding.descriptor_fingerprint {
            return Err(AiError::Conflict);
        }
        if serialized_len(&draft.payload)? as u64 > descriptor.maximum_payload_bytes {
            return Err(AiError::InvalidInput(
                "UI intent payload exceeds the configured limit".to_owned(),
            ));
        }
        let validator = jsonschema::validator_for(&descriptor.schema).map_err(|_| {
            AiError::InvalidConfiguration("registered UI intent schema is invalid".to_owned())
        })?;
        if !validator.is_valid(&draft.payload) {
            return Err(AiError::InvalidInput(
                "UI intent payload does not match the registered schema".to_owned(),
            ));
        }
        Ok(ValidatedAiUiIntent {
            id: Uuid::new_v4(),
            binding: binding.clone(),
            payload: draft.payload,
        })
    }
}
