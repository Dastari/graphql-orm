//! Harness model capability summary and catalog entry contracts.

use std::collections::BTreeSet;

use async_graphql::SimpleObject;
use serde::{Deserialize, Serialize};

use crate::AiError;

use super::super::{MAX_AI_HARNESS_MODEL_OPTIONS, validate_display_text};
use super::option_descriptor::{AiProviderOptionDescriptor, AiProviderOptionDescriptorView};
#[cfg(doc)]
use super::service::AiHarnessModelCatalogService;

/// Redacted capability summary for one harness model entry.
///
/// Informational negotiation metadata only; does not authorize tool execution,
/// file/image egress, or hidden reasoning disclosure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessModelCapabilitiesView {
    /// Streaming text output.
    pub streaming: bool,
    /// Image input support.
    pub image_input: bool,
    /// File input support.
    pub file_input: bool,
    /// Custom application tool support.
    pub custom_tools: bool,
    /// Structured JSON output support.
    pub structured_output: bool,
    /// Visible user-facing reasoning summaries (never hidden chain-of-thought).
    pub visible_reasoning_summaries: bool,
    /// Executes locally within the deployment boundary.
    pub local: bool,
}

/// Validated model and option catalog entry returned by
/// [`AiHarnessModelCatalogService`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiHarnessModelCatalogEntry {
    /// Exact provider/harness model identifier.
    pub model_id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Known maximum context window in tokens.
    pub context_window: Option<i64>,
    /// Known maximum output tokens per turn.
    pub max_output_tokens: Option<i64>,
    /// Typed option descriptors (reasoning effort, mode, toggles) for this model.
    pub option_descriptors: Vec<AiProviderOptionDescriptor>,
    /// Redacted model capability flags.
    pub capabilities: AiHarnessModelCapabilitiesView,
}

impl AiHarnessModelCatalogEntry {
    /// Validates model identifiers, token ceilings, and option descriptors.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if any identifier/label is invalid,
    /// token counts are non-positive, option descriptors exceed
    /// [`MAX_AI_HARNESS_MODEL_OPTIONS`], or option IDs are duplicated.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_display_text(&self.model_id, "model id")?;
        validate_display_text(&self.display_name, "model display name")?;
        if self.context_window.is_some_and(|value| value <= 0)
            || self.max_output_tokens.is_some_and(|value| value <= 0)
            || self.option_descriptors.len() > MAX_AI_HARNESS_MODEL_OPTIONS
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness model catalog entry".to_owned(),
            ));
        }
        let mut seen_option_ids = BTreeSet::new();
        for descriptor in &self.option_descriptors {
            descriptor.validate()?;
            if !seen_option_ids.insert(descriptor.id()) {
                return Err(AiError::InvalidInput(
                    "duplicate AI harness model option id".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Projects this catalog entry into its GraphQL view.
    pub fn to_view(&self) -> AiHarnessModelCatalogEntryView {
        AiHarnessModelCatalogEntryView {
            model_id: self.model_id.clone(),
            display_name: self.display_name.clone(),
            context_window: self.context_window,
            max_output_tokens: self.max_output_tokens,
            option_descriptors: self
                .option_descriptors
                .iter()
                .map(AiProviderOptionDescriptor::to_view)
                .collect(),
            capabilities: self.capabilities,
        }
    }
}

/// GraphQL view of one [`AiHarnessModelCatalogEntry`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessModelCatalogEntryView {
    /// Exact provider/harness model identifier.
    pub model_id: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Known maximum context window in tokens.
    pub context_window: Option<i64>,
    /// Known maximum output tokens per turn.
    pub max_output_tokens: Option<i64>,
    /// Typed option descriptors projected for GraphQL clients.
    pub option_descriptors: Vec<AiProviderOptionDescriptorView>,
    /// Redacted model capability flags.
    pub capabilities: AiHarnessModelCapabilitiesView,
}
