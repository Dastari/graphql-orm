//! Authorized `describe_type` request and its rendered page.

use std::collections::BTreeMap;

use serde_json::json;

use super::description::AiCapabilityDescribedOperation;
use super::refusals::AI_CAPABILITY_TYPE_UNKNOWN;
use super::response_bounds::{TYPE_PAGE_BYTES_EXCEEDED, bound_metadata};
use crate::AiError;

/// Authorized `describe_type` request: one named type of one loaded
/// operation's signature.
///
/// Construction proves the loaded reference belongs to this run and the
/// capability and operation still pass current fingerprint and host-policy
/// checks. The host renders the page from the registered capability with
/// [`crate::AiCapabilitySignature::describe_type`].
#[derive(Clone, Debug)]
pub struct AiCapabilityTypeRequest {
    pub(super) operation: AiCapabilityDescribedOperation,
    pub(super) type_name: String,
    pub(super) offset: u32,
    pub(super) limit: u16,
    pub(super) maximum_bytes: u32,
    /// Index descriptions of the capability's top-level scalar fields and
    /// relationships, added to the root selection page.
    pub(super) field_descriptions: BTreeMap<String, String>,
}

impl AiCapabilityTypeRequest {
    /// Exact root operation the type belongs to.
    pub const fn operation(&self) -> &AiCapabilityDescribedOperation {
        &self.operation
    }

    /// Requested type name.
    pub fn type_name(&self) -> &str {
        &self.type_name
    }

    /// First field or value of the requested page.
    pub const fn offset(&self) -> u32 {
        self.offset
    }

    /// Maximum fields or values in the requested page.
    pub const fn limit(&self) -> u16 {
        self.limit
    }

    /// Renders the page from the operation's signature.
    ///
    /// The root selection page also carries each top-level field's
    /// model-safe index description.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_TYPE_UNKNOWN`] when the signature defines no such type,
    /// or a bounded retry error when the serialized page exceeds the session limit.
    pub fn render(
        &self,
        signature: &crate::AiCapabilitySignature,
    ) -> Result<serde_json::Value, AiError> {
        let mut page = signature
            .describe_type(&self.type_name, self.offset, self.limit)
            .ok_or_else(|| AiError::InvalidInput(AI_CAPABILITY_TYPE_UNKNOWN.to_owned()))?;
        if self.type_name == crate::AI_CAPABILITY_SELECTION_TYPE
            && let Some(fields) = page
                .get_mut("fields")
                .and_then(serde_json::Value::as_array_mut)
        {
            for field in fields {
                let description = field
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|name| self.field_descriptions.get(name))
                    .filter(|description| !description.is_empty())
                    .cloned();
                if let (Some(object), Some(description)) = (field.as_object_mut(), description) {
                    object.insert("description".to_owned(), json!(description));
                }
            }
        }
        if let Some(object) = page.as_object_mut() {
            object.insert("operation".to_owned(), json!(self.operation.operation_name));
        }
        bound_metadata(&page, self.maximum_bytes as usize, TYPE_PAGE_BYTES_EXCEEDED)?;
        Ok(page)
    }
}
