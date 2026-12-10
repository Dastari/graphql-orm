use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{AiError, DataClassification, ProviderKind, ToolMaturity};

use super::budget::{AiRuleBudgetCeilings, budget_is_no_broader};
use super::enums::{AiRuleApprovalRequirement, AiRuleProviderCapability};

/// Complete constraints contributed by a deployment or one stored rule layer.
///
/// An absent allowlist means this layer does not constrain that dimension. It
/// does not grant access: ordinary registration, enablement, authorization,
/// egress, approval, and budget checks remain independently mandatory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRuleConstraints {
    /// Whether AI remains enabled under this layer.
    pub enabled: bool,
    /// Maximum model-facing data classification.
    pub maximum_classification: DataClassification,
    /// Maximum application-tool maturity.
    pub maximum_tool_maturity: ToolMaturity,
    /// Minimum independent approval behavior.
    pub approval_requirement: AiRuleApprovalRequirement,
    /// Optional exact tool-descriptor fingerprint allowlist.
    pub allowed_tool_fingerprints: Option<BTreeSet<String>>,
    /// Optional provider-family allowlist.
    pub allowed_provider_kinds: Option<BTreeSet<ProviderKind>>,
    /// Optional provider-capability allowlist.
    pub allowed_provider_capabilities: Option<BTreeSet<AiRuleProviderCapability>>,
    /// Whether provider-retained content/state remains eligible for separate
    /// egress authorization.
    pub allow_provider_retention: bool,
    /// Whether user-owned provider credentials remain eligible under separate
    /// secret/configuration policy.
    pub allow_byok: bool,
    /// Run ceilings.
    pub budget: AiRuleBudgetCeilings,
}

impl AiRuleConstraints {
    /// Validates bounded, non-secret constraints.
    ///
    /// # Errors
    ///
    /// Returns an error for secret classification, malformed tool fingerprints,
    /// oversized provider/capability allowlists,
    /// invalid capability combinations, or invalid budget ceilings.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.maximum_classification == DataClassification::Secret {
            return Err(AiError::InvalidConfiguration(
                "hierarchical rules cannot permit secrets".to_owned(),
            ));
        }
        if self
            .allowed_tool_fingerprints
            .as_ref()
            .is_some_and(|values| {
                values.len() > 256
                    || values.iter().any(|value| {
                        value.len() != 64
                            || !value
                                .bytes()
                                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    })
            })
            || self
                .allowed_provider_kinds
                .as_ref()
                .is_some_and(|values| values.len() > 16)
            || self
                .allowed_provider_capabilities
                .as_ref()
                .is_some_and(|values| values.len() > 32)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid hierarchical rule allowlist".to_owned(),
            ));
        }
        if self
            .allowed_provider_capabilities
            .as_ref()
            .is_some_and(|values| {
                values.contains(&AiRuleProviderCapability::ParallelToolCalls)
                    && !values.contains(&AiRuleProviderCapability::CustomTools)
            })
        {
            return Err(AiError::InvalidConfiguration(
                "parallel tools require custom-tool capability".to_owned(),
            ));
        }
        self.budget.validate()
    }

    /// Intersects two independently valid constraint sets.
    ///
    /// # Errors
    ///
    /// Returns an error when either input violates the rule contract.
    pub fn narrow(&self, other: &Self) -> Result<Self, AiError> {
        self.validate()?;
        other.validate()?;
        let narrowed = Self {
            enabled: self.enabled && other.enabled,
            maximum_classification: self
                .maximum_classification
                .min(other.maximum_classification),
            maximum_tool_maturity: self.maximum_tool_maturity.min(other.maximum_tool_maturity),
            approval_requirement: self.approval_requirement.max(other.approval_requirement),
            allowed_tool_fingerprints: intersect_optional_sets(
                &self.allowed_tool_fingerprints,
                &other.allowed_tool_fingerprints,
            ),
            allowed_provider_kinds: intersect_optional_sets(
                &self.allowed_provider_kinds,
                &other.allowed_provider_kinds,
            ),
            allowed_provider_capabilities: intersect_optional_sets(
                &self.allowed_provider_capabilities,
                &other.allowed_provider_capabilities,
            ),
            allow_provider_retention: self.allow_provider_retention
                && other.allow_provider_retention,
            allow_byok: self.allow_byok && other.allow_byok,
            budget: self.budget.narrow(&other.budget),
        };
        narrowed.validate()?;
        Ok(narrowed)
    }

    /// Returns whether this set is no broader than `ceiling` in every
    /// dimension.
    ///
    /// # Errors
    ///
    /// Returns an error when either set is invalid.
    pub fn is_no_broader_than(&self, ceiling: &Self) -> Result<bool, AiError> {
        self.validate()?;
        ceiling.validate()?;
        Ok((!self.enabled || ceiling.enabled)
            && self.maximum_classification <= ceiling.maximum_classification
            && self.maximum_tool_maturity <= ceiling.maximum_tool_maturity
            && self.approval_requirement >= ceiling.approval_requirement
            && optional_set_is_subset(
                &self.allowed_tool_fingerprints,
                &ceiling.allowed_tool_fingerprints,
            )
            && optional_set_is_subset(
                &self.allowed_provider_kinds,
                &ceiling.allowed_provider_kinds,
            )
            && optional_set_is_subset(
                &self.allowed_provider_capabilities,
                &ceiling.allowed_provider_capabilities,
            )
            && (!self.allow_provider_retention || ceiling.allow_provider_retention)
            && (!self.allow_byok || ceiling.allow_byok)
            && budget_is_no_broader(&self.budget, &ceiling.budget))
    }
}

fn intersect_optional_sets<T: Clone + Ord>(
    left: &Option<BTreeSet<T>>,
    right: &Option<BTreeSet<T>>,
) -> Option<BTreeSet<T>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.intersection(right).cloned().collect()),
        (Some(values), None) | (None, Some(values)) => Some(values.clone()),
        (None, None) => None,
    }
}

fn optional_set_is_subset<T: Ord>(
    value: &Option<BTreeSet<T>>,
    ceiling: &Option<BTreeSet<T>>,
) -> bool {
    match (value, ceiling) {
        (None, _) | (Some(_), None) => true,
        (Some(value), Some(ceiling)) => value.is_subset(ceiling),
    }
}
