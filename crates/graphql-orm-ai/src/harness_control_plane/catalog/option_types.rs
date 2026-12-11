//! Provider/model option role, kind, and selectable choice contracts.

use async_graphql::{Enum, SimpleObject};
use serde::{Deserialize, Serialize};

use crate::AiError;

use super::super::{validate_display_text, validate_identifier, validate_optional_display_text};
#[cfg(doc)]
use super::option_descriptor::{AiProviderOptionDescriptor, AiProviderOptionDescriptorView};

/// Semantic role of one provider/model option descriptor.
///
/// Enables UIs and callers to render reasoning-effort controls, mode switches,
/// and other typed model parameters uniformly without parsing provider-specific
/// names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiProviderOptionRole {
    /// Reasoning effort / thinking budget control.
    Reasoning,
    /// Execution or collaboration mode control.
    Mode,
    /// Any other reviewed provider/model parameter.
    Other,
}

/// Discriminator for a GraphQL-projected [`AiProviderOptionDescriptorView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiProviderOptionKind {
    /// Single-value choice from a bounded set of string options.
    Select,
    /// Two-state boolean toggle.
    Boolean,
}

/// One selectable choice inside a [`AiProviderOptionDescriptor::Select`] option.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProviderOptionChoice {
    /// Stable option value sent to or returned by the harness contract.
    pub value: String,
    /// Human-readable display label.
    pub label: String,
    /// Optional short description of the choice.
    pub description: Option<String>,
}

impl AiProviderOptionChoice {
    /// Validates choice bounds and rejects control characters.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `value`, `label`, or `description`
    /// is empty, exceeds bounds, or contains control characters.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_identifier(&self.value, "option choice value")?;
        validate_display_text(&self.label, "option choice label")?;
        validate_optional_display_text(self.description.as_deref(), "option choice description")?;
        Ok(())
    }
}
