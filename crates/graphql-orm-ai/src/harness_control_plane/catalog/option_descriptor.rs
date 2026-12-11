//! Typed provider/model option descriptors and their GraphQL view projection.

use std::collections::BTreeSet;

use async_graphql::SimpleObject;
use serde::{Deserialize, Serialize};

use crate::{AiError, ModelReasoningEffort, ModelReasoningEffortProfile};

use super::super::{MAX_AI_HARNESS_OPTION_CHOICES, validate_display_text, validate_identifier};
use super::option_types::{AiProviderOptionChoice, AiProviderOptionKind, AiProviderOptionRole};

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
