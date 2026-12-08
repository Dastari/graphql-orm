use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use super::constraints::{AiRuleConstraints, AiRuleProviderCapability};
use crate::{AiApprovalRule, AiError, AiScope, DataClassification, ProviderKind, ToolMaturity};

/// One exact persisted layer/version contributing to a resolved rule set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiAppliedRuleLayer {
    /// Exact scope.
    pub scope: AiScope,
    /// Compare-and-swap version read during resolution.
    pub row_version: i64,
}

/// Effective intersection of deployment and every host-resolved rule layer.
///
/// This value proves only rule narrowing and exact layer versions. It never
/// proves current resource authorization, tool enablement, egress approval,
/// provider routing, spend reservation, or one-shot approval consumption.
#[derive(Clone, Debug)]
pub struct AiResolvedRuleSet {
    target_scope: AiScope,
    constraints: AiRuleConstraints,
    applied_layers: Vec<AiAppliedRuleLayer>,
    fingerprint: String,
}

impl AiResolvedRuleSet {
    /// Exact target scope.
    pub fn target_scope(&self) -> &AiScope {
        &self.target_scope
    }

    /// Effective rule constraints.
    pub fn constraints(&self) -> &AiRuleConstraints {
        &self.constraints
    }

    /// Broadest-to-most-specific persisted layer versions.
    pub fn applied_layers(&self) -> &[AiAppliedRuleLayer] {
        &self.applied_layers
    }

    /// Canonical SHA-256 fingerprint of the target, effective constraints, and
    /// exact applied versions.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Evaluates only the hierarchical rule constraints for one registered
    /// tool fingerprint/maturity/approval rule.
    ///
    /// `None` means rules reject the tool. A returned approval rule is still
    /// subject to ordinary tool authorization and one-shot approval handling.
    pub fn constrain_tool(
        &self,
        descriptor_fingerprint: &str,
        maturity: ToolMaturity,
        descriptor_approval: AiApprovalRule,
    ) -> Option<AiApprovalRule> {
        if !self.constraints.enabled
            || maturity > self.constraints.maximum_tool_maturity
            || self
                .constraints
                .allowed_tool_fingerprints
                .as_ref()
                .is_some_and(|values| !values.contains(descriptor_fingerprint))
        {
            return None;
        }
        let approval = self
            .constraints
            .approval_requirement
            .apply(descriptor_approval);
        (approval != AiApprovalRule::Never).then_some(approval)
    }

    /// Evaluates only hierarchical provider, capability, classification,
    /// retention, and BYOK constraints.
    ///
    /// A `true` result grants no provider or disclosure authority. The caller
    /// must still prove current principal, route, egress, budget reservation,
    /// profile, attachment, and provider-specific requirements.
    pub fn permits_provider_request(
        &self,
        provider_kind: &ProviderKind,
        capabilities: &BTreeSet<AiRuleProviderCapability>,
        classification: DataClassification,
        uses_provider_retention: bool,
        uses_byok: bool,
    ) -> bool {
        self.constraints.enabled
            && classification <= self.constraints.maximum_classification
            && self
                .constraints
                .allowed_provider_kinds
                .as_ref()
                .is_none_or(|values| values.contains(provider_kind))
            && self
                .constraints
                .allowed_provider_capabilities
                .as_ref()
                .is_none_or(|values| capabilities.is_subset(values))
            && (!uses_provider_retention || self.constraints.allow_provider_retention)
            && (!uses_byok || self.constraints.allow_byok)
    }

    pub(crate) fn new(
        target_scope: AiScope,
        constraints: AiRuleConstraints,
        applied_layers: Vec<AiAppliedRuleLayer>,
    ) -> Result<Self, AiError> {
        validate_rule_scope(&target_scope)?;
        constraints.validate()?;
        validate_applied_rule_layers(&target_scope, &applied_layers)?;
        let fingerprint = resolved_rule_fingerprint(&target_scope, &constraints, &applied_layers)?;
        Ok(Self {
            target_scope,
            constraints,
            applied_layers,
            fingerprint,
        })
    }
}

/// Fresh current-principal rule resolution used at a durable agent boundary.
///
/// The contained rule set is still only constraint evidence. The evaluation
/// timestamp lets bounded coordinators enforce elapsed-time ceilings without
/// trusting wall-clock values supplied by a model or planner.
#[derive(Clone, Debug)]
pub struct AiAgentRuleResolution {
    rules: AiResolvedRuleSet,
    evaluated_at: OffsetDateTime,
}

impl AiAgentRuleResolution {
    /// Creates a rule resolution from a trusted current-principal resolver.
    ///
    /// Alternative resolver implementations must use their trusted clock and
    /// must not accept this timestamp from GraphQL or model input.
    ///
    /// # Errors
    ///
    /// Returns an error when the timestamp cannot be represented as a whole
    /// Unix second or the rule fingerprint is malformed.
    pub fn new(rules: AiResolvedRuleSet, evaluated_at: OffsetDateTime) -> Result<Self, AiError> {
        let evaluated_at = OffsetDateTime::from_unix_timestamp(evaluated_at.unix_timestamp())
            .map_err(|_| {
                AiError::InvalidConfiguration("invalid rule evaluation time".to_owned())
            })?;
        if rules.fingerprint.len() != 64
            || !rules
                .fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(AiError::InvalidConfiguration(
                "invalid resolved rule fingerprint".to_owned(),
            ));
        }
        Ok(Self {
            rules,
            evaluated_at,
        })
    }

    /// Current effective constraint evidence.
    pub fn rules(&self) -> &AiResolvedRuleSet {
        &self.rules
    }

    /// Trusted whole-second evaluation time.
    pub const fn evaluated_at(&self) -> OffsetDateTime {
        self.evaluated_at
    }
}

pub(crate) fn validate_rule_scope(scope: &AiScope) -> Result<(), AiError> {
    let no_control = |value: &str| !value.chars().any(char::is_control);
    if !crate::domain::scope_within_persistence_bounds(scope)
        || !no_control(&scope.kind)
        || !no_control(&scope.id)
        || scope
            .tenant_id
            .as_deref()
            .is_some_and(|value| !no_control(value))
    {
        return Err(AiError::InvalidConfiguration(
            "invalid resolved rule scope".to_owned(),
        ));
    }
    Ok(())
}

fn validate_applied_rule_layers(
    target_scope: &AiScope,
    applied_layers: &[AiAppliedRuleLayer],
) -> Result<(), AiError> {
    if applied_layers.len() > 16
        || (!applied_layers.is_empty()
            && applied_layers.last().map(|layer| &layer.scope) != Some(target_scope))
    {
        return Err(AiError::InvalidConfiguration(
            "invalid resolved rule layer ordering".to_owned(),
        ));
    }

    let mut identities = BTreeSet::new();
    let mut tenant_specific = false;
    for layer in applied_layers {
        validate_rule_scope(&layer.scope)?;
        if layer.row_version < 0 || !identities.insert(layer.scope.clone()) {
            return Err(AiError::InvalidConfiguration(
                "invalid resolved rule layer evidence".to_owned(),
            ));
        }
        match (&target_scope.tenant_id, &layer.scope.tenant_id) {
            (None, Some(_)) => {
                return Err(AiError::InvalidConfiguration(
                    "tenant-inconsistent resolved rule layer".to_owned(),
                ));
            }
            (Some(target), Some(layer_tenant)) if target != layer_tenant => {
                return Err(AiError::InvalidConfiguration(
                    "tenant-inconsistent resolved rule layer".to_owned(),
                ));
            }
            (_, Some(_)) => tenant_specific = true,
            (Some(_), None) if tenant_specific => {
                return Err(AiError::InvalidConfiguration(
                    "invalid resolved rule layer ordering".to_owned(),
                ));
            }
            (None, None) | (Some(_), None) => {}
        }
    }
    Ok(())
}

fn resolved_rule_fingerprint(
    target_scope: &AiScope,
    constraints: &AiRuleConstraints,
    layers: &[AiAppliedRuleLayer],
) -> Result<String, AiError> {
    let value = serde_json::json!({
        "format": "graphql-orm-ai-resolved-rules-v1",
        "target_scope": target_scope,
        "constraints": constraints,
        "layers": layers,
    });
    let bytes = serde_json::to_vec(&value).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}
