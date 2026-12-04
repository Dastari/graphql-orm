//! Typed harness model and option catalog contracts.

use std::collections::BTreeSet;

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, SimpleObject};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{AiError, AiScope, ModelReasoningEffort, ModelReasoningEffortProfile};

use super::{
    AiHarnessInstanceId, MAX_AI_HARNESS_MODEL_OPTIONS, MAX_AI_HARNESS_OPTION_CHOICES,
    validate_display_text, validate_identifier, validate_optional_display_text,
};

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

/// Typed provider/model option descriptor generalizing
/// [`ModelReasoningEffortProfile`].
///
/// Option descriptors are negotiation/UI metadata only; selecting an option
/// never grants hidden chain-of-thought disclosure, tool authority, or egress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiProviderOptionDescriptor {
    /// Bounded choice selector.
    Select {
        /// Stable option identifier (for example `reasoning_effort` or `mode`).
        id: String,
        /// Human-readable option label.
        label: String,
        /// Reviewed selectable choices in display order.
        options: Vec<AiProviderOptionChoice>,
        /// Optional default choice value (must match one entry in `options`).
        default_value: Option<String>,
        /// Optional currently active choice value (must match one entry in `options`).
        current_value: Option<String>,
        /// Semantic role of this selector.
        role: AiProviderOptionRole,
    },
    /// Boolean toggle option.
    Boolean {
        /// Stable option identifier.
        id: String,
        /// Human-readable option label.
        label: String,
        /// Optional default boolean value.
        default_value: Option<bool>,
        /// Current boolean value.
        current_value: bool,
        /// Semantic role of this toggle.
        role: AiProviderOptionRole,
    },
}

impl AiProviderOptionDescriptor {
    /// Builds a validated [`AiProviderOptionRole::Reasoning`] select descriptor
    /// from an existing reviewed [`ModelReasoningEffortProfile`].
    ///
    /// If `current_value` is `Some(effort)` and admitted by `profile`, it is
    /// recorded as `current_value`; [`ModelReasoningEffort::Unspecified`] or an
    /// unsupported value leaves `current_value` as `None`.
    pub fn from_reasoning_effort_profile(
        profile: &ModelReasoningEffortProfile,
        current_value: Option<ModelReasoningEffort>,
    ) -> Self {
        let options = profile
            .supported()
            .iter()
            .map(|effort| AiProviderOptionChoice {
                value: effort.as_str().to_owned(),
                label: reasoning_effort_label(*effort).to_owned(),
                description: None,
            })
            .collect();
        let current_value = current_value
            .filter(|effort| profile.supports(*effort))
            .map(|effort| effort.as_str().to_owned());
        Self::Select {
            id: "reasoning_effort".to_owned(),
            label: "Reasoning Effort".to_owned(),
            options,
            default_value: Some(profile.default().as_str().to_owned()),
            current_value,
            role: AiProviderOptionRole::Reasoning,
        }
    }

    /// Returns this option's stable identifier.
    pub fn id(&self) -> &str {
        match self {
            Self::Select { id, .. } | Self::Boolean { id, .. } => id,
        }
    }

    /// Validates option bounds, choice uniqueness, and default/current membership.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when identifiers/labels are invalid,
    /// choices are empty/duplicate/over-limit, or default/current values are
    /// not present in `options`.
    pub fn validate(&self) -> Result<(), AiError> {
        match self {
            Self::Select {
                id,
                label,
                options,
                default_value,
                current_value,
                role: _,
            } => {
                validate_identifier(id, "option id")?;
                validate_display_text(label, "option label")?;
                if options.is_empty() || options.len() > MAX_AI_HARNESS_OPTION_CHOICES {
                    return Err(AiError::InvalidInput(
                        "AI harness select option must contain between 1 and 64 choices".to_owned(),
                    ));
                }
                let mut seen = BTreeSet::new();
                for choice in options {
                    choice.validate()?;
                    if !seen.insert(choice.value.as_str()) {
                        return Err(AiError::InvalidInput(
                            "duplicate AI harness option choice value".to_owned(),
                        ));
                    }
                }
                if let Some(default_value) = default_value
                    && !seen.contains(default_value.as_str())
                {
                    return Err(AiError::InvalidInput(
                        "AI harness select option default is not in choices".to_owned(),
                    ));
                }
                if let Some(current_value) = current_value
                    && !seen.contains(current_value.as_str())
                {
                    return Err(AiError::InvalidInput(
                        "AI harness select option current value is not in choices".to_owned(),
                    ));
                }
                Ok(())
            }
            Self::Boolean {
                id,
                label,
                default_value: _,
                current_value: _,
                role: _,
            } => {
                validate_identifier(id, "option id")?;
                validate_display_text(label, "option label")?;
                Ok(())
            }
        }
    }

    /// Projects this descriptor into its GraphQL output view.
    pub fn to_view(&self) -> AiProviderOptionDescriptorView {
        match self {
            Self::Select {
                id,
                label,
                options,
                default_value,
                current_value,
                role,
            } => AiProviderOptionDescriptorView {
                id: id.clone(),
                label: label.clone(),
                kind: AiProviderOptionKind::Select,
                role: *role,
                options: options.clone(),
                default_value: default_value.clone(),
                current_value: current_value.clone(),
                default_bool: None,
                current_bool: None,
            },
            Self::Boolean {
                id,
                label,
                default_value,
                current_value,
                role,
            } => AiProviderOptionDescriptorView {
                id: id.clone(),
                label: label.clone(),
                kind: AiProviderOptionKind::Boolean,
                role: *role,
                options: Vec::new(),
                default_value: None,
                current_value: None,
                default_bool: *default_value,
                current_bool: Some(*current_value),
            },
        }
    }
}

/// GraphQL view of one [`AiProviderOptionDescriptor`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProviderOptionDescriptorView {
    /// Stable option identifier.
    pub id: String,
    /// Human-readable option label.
    pub label: String,
    /// Option discriminator (`SELECT` or `BOOLEAN`).
    pub kind: AiProviderOptionKind,
    /// Semantic role (`REASONING`, `MODE`, or `OTHER`).
    pub role: AiProviderOptionRole,
    /// Selectable choices for `SELECT` options; empty for `BOOLEAN` options.
    pub options: Vec<AiProviderOptionChoice>,
    /// Default string value for `SELECT` options.
    pub default_value: Option<String>,
    /// Current string value for `SELECT` options.
    pub current_value: Option<String>,
    /// Default boolean value for `BOOLEAN` options.
    pub default_bool: Option<bool>,
    /// Current boolean value for `BOOLEAN` options.
    pub current_bool: Option<bool>,
}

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

/// Host-owned model and option catalog service for AI harness instances.
#[async_trait]
pub trait AiHarnessModelCatalogService: Send + Sync {
    /// Lists the bounded model and option catalog for one `instance_id`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when access is denied,
    /// [`AiError::NotFound`] when the instance is unknown, or another
    /// [`AiError`] on failure.
    async fn list_models(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError>;
}

fn reasoning_effort_label(effort: ModelReasoningEffort) -> &'static str {
    match effort {
        ModelReasoningEffort::Unspecified => "Default",
        ModelReasoningEffort::None => "None",
        ModelReasoningEffort::Low => "Low",
        ModelReasoningEffort::Medium => "Medium",
        ModelReasoningEffort::High => "High",
        ModelReasoningEffort::XHigh => "Extra High",
        ModelReasoningEffort::Max => "Max",
        ModelReasoningEffort::Ultra => "Ultra",
    }
}
