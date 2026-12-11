use std::collections::{BTreeMap, BTreeSet};

use crate::persistence::{AiAuditEventRecord, AiBudgetPolicyRecord, AiPricingPolicyRecord};
use crate::{
    AiBudgetAmounts, AiBudgetPolicyManagementLimits, AiError, AiPricingCatalogManagementLimits,
    AiRestoreAuditStatus, AiScope,
};

use super::facts::{audit_status, serialized_digest};
use super::limits::AiRestorePolicyAuditLimits;

pub(super) struct CollectedPolicyRows {
    pub(super) limits: AiRestorePolicyAuditLimits,
    pub(super) budget_policies: Vec<AiBudgetPolicyRecord>,
    pub(super) pricing_policies: Vec<AiPricingPolicyRecord>,
    pub(super) pricing_audits: Vec<AiAuditEventRecord>,
    pub(super) budget_provision_audits: Vec<AiAuditEventRecord>,
}

#[derive(serde::Serialize)]
pub(super) struct PolicyAuditEvidence {
    limits: PolicyLimitEvidence,
    budget_rows_digest: Option<String>,
    budget_provision_audit_rows_digest: Option<String>,
    pricing_rows_digest: Option<String>,
    pricing_audit_rows_digest: Option<String>,
}

#[derive(serde::Serialize)]
struct PolicyLimitEvidence {
    budget_ceiling: AiBudgetAmounts,
    maximum_budget_policies_per_scope: usize,
    maximum_budget_policies: usize,
    maximum_fixed_call_microunits: u64,
    maximum_token_rate_microunits_per_million: u64,
    maximum_builtin_tool_microunits_per_call: u64,
    maximum_pricing_versions_per_route: usize,
    maximum_pricing_policies: usize,
    maximum_audit_events: usize,
}

pub(super) struct PolicyAuditOutcome {
    pub(super) budget_status: AiRestoreAuditStatus,
    pub(super) pricing_status: AiRestoreAuditStatus,
    pub(super) invalid_budget_policy_count: u64,
    pub(super) invalid_pricing_policy_count: u64,
    pub(super) evidence: PolicyAuditEvidence,
}

impl CollectedPolicyRows {
    pub(super) fn audit(mut self) -> Result<PolicyAuditOutcome, AiError> {
        // Timestamp ties at the SQL sentinel boundary cannot enter accepted
        // evidence: an overflow clears the whole dependent category, while a
        // complete scan contains every row and is canonically sorted by ID.
        // Provisioned policies are validated against their own action-filtered
        // creation facts, at most one per policy; more facts than the policy
        // bound leaves the category incomplete.
        let budget_truncated = self.budget_policies.len() > self.limits.maximum_budget_policies()
            || self.budget_provision_audits.len() > self.limits.maximum_budget_policies();
        if budget_truncated {
            self.budget_policies.clear();
        }
        self.budget_policies
            .sort_by_key(|record| (record.updated_at, record.id));
        if budget_truncated {
            self.budget_provision_audits.clear();
        }
        self.budget_provision_audits
            .sort_by_key(|record| (record.created_at, record.id));
        let (budget_rows_digest, budget_provision_audit_rows_digest) = if budget_truncated {
            (None, None)
        } else {
            (
                Some(serialized_digest(&self.budget_policies)?),
                Some(serialized_digest(&self.budget_provision_audits)?),
            )
        };
        let invalid_budget_policy_count = if budget_truncated {
            0
        } else {
            let provision_audits = self.budget_provision_audits.iter().collect::<Vec<_>>();
            invalid_budget_policy_count(
                &self.budget_policies,
                &provision_audits,
                self.limits.budget_management(),
            )
        };

        let pricing_truncated = self.pricing_policies.len()
            > self.limits.maximum_pricing_policies()
            || self.pricing_audits.len() > self.limits.maximum_audit_events();
        if pricing_truncated {
            self.pricing_policies.clear();
            self.pricing_audits.clear();
        } else {
            self.pricing_audits.retain(|record| {
                record.action == "ai.pricing_policy.create"
                    || record.resource_kind == "pricing_policy"
            });
        }
        self.pricing_policies
            .sort_by_key(|record| (record.created_at, record.id));
        self.pricing_audits
            .sort_by_key(|record| (record.created_at, record.id));
        let (pricing_rows_digest, pricing_audit_rows_digest) = if pricing_truncated {
            (None, None)
        } else {
            (
                Some(serialized_digest(&self.pricing_policies)?),
                Some(serialized_digest(&self.pricing_audits)?),
            )
        };
        let invalid_pricing_policy_count = if pricing_truncated {
            0
        } else {
            invalid_pricing_policy_count(
                &self.pricing_policies,
                &self.pricing_audits,
                self.limits.pricing_management(),
            )
        };

        Ok(PolicyAuditOutcome {
            budget_status: audit_status(budget_truncated, invalid_budget_policy_count),
            pricing_status: audit_status(pricing_truncated, invalid_pricing_policy_count),
            invalid_budget_policy_count,
            invalid_pricing_policy_count,
            evidence: PolicyAuditEvidence {
                limits: PolicyLimitEvidence::from(self.limits),
                budget_rows_digest,
                budget_provision_audit_rows_digest,
                pricing_rows_digest,
                pricing_audit_rows_digest,
            },
        })
    }
}

impl From<AiRestorePolicyAuditLimits> for PolicyLimitEvidence {
    fn from(value: AiRestorePolicyAuditLimits) -> Self {
        let budget = value.budget_management();
        let pricing = value.pricing_management();
        Self {
            budget_ceiling: budget.maximum_ceiling(),
            maximum_budget_policies_per_scope: budget.maximum_policies_per_scope(),
            maximum_budget_policies: value.maximum_budget_policies(),
            maximum_fixed_call_microunits: pricing.maximum_fixed_call_microunits(),
            maximum_token_rate_microunits_per_million: pricing
                .maximum_token_rate_microunits_per_million(),
            maximum_builtin_tool_microunits_per_call: pricing
                .maximum_builtin_tool_microunits_per_call(),
            maximum_pricing_versions_per_route: pricing.maximum_versions_per_route(),
            maximum_pricing_policies: value.maximum_pricing_policies(),
            maximum_audit_events: value.maximum_audit_events(),
        }
    }
}

fn invalid_budget_policy_count(
    records: &[AiBudgetPolicyRecord],
    provision_audits: &[&AiAuditEventRecord],
    limits: AiBudgetPolicyManagementLimits,
) -> u64 {
    let mut invalid = BTreeSet::new();
    let mut scopes = BTreeMap::<&str, Vec<uuid::Uuid>>::new();
    for record in records {
        scopes
            .entry(record.scope_key.as_str())
            .or_default()
            .push(record.id);
        if !restored_budget_policy_is_valid(record, limits.maximum_ceiling())
            || !restored_budget_policy_provenance_is_valid(record, provision_audits)
        {
            invalid.insert(record.id);
        }
    }
    for ids in scopes
        .values()
        .filter(|ids| ids.len() > limits.maximum_policies_per_scope())
    {
        invalid.extend(ids.iter().copied());
    }
    invalid.len() as u64
}

/// An interactive policy has no provenance. A provisioned one must carry a
/// valid deployment actor, its derived ID, and exactly one matching creation
/// audit fact.
fn restored_budget_policy_provenance_is_valid(
    record: &AiBudgetPolicyRecord,
    provision_audits: &[&AiAuditEventRecord],
) -> bool {
    let Some(actor) = record.provisioned_by.as_deref() else {
        return true;
    };
    let resource_reference = record.id.to_string();
    let mut linked = provision_audits
        .iter()
        .filter(|audit| audit.resource_reference == resource_reference);
    let (Some(audit), None) = (linked.next(), linked.next()) else {
        return false;
    };
    crate::orm_budget_provisioning::valid_deployment_actor(actor)
        && record.id
            == crate::orm_budget_provisioning::deployment_budget_policy_id(
                actor,
                &record.scope_key,
                record.principal_kind.as_deref(),
                record.principal_subject.as_deref(),
                &record.interval_kind,
            )
        && audit.actor_principal_kind == crate::AI_DEPLOYMENT_ACTOR_KIND
        && audit.actor_subject == actor
        && audit.resource_kind == "budget_policy"
        && audit.outcome == "allowed"
        && audit.reason_code == crate::orm_budget_provisioning::DEPLOYMENT_BUDGET_POLICY_REASON
}

fn restored_budget_policy_is_valid(
    record: &AiBudgetPolicyRecord,
    maximum: AiBudgetAmounts,
) -> bool {
    let scope = AiScope {
        kind: record.scope_kind.clone(),
        id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
    };
    let principal_is_valid = match (
        record.principal_kind.as_deref(),
        record.principal_subject.as_deref(),
    ) {
        (None, None) => true,
        (Some(kind), Some(subject)) => {
            valid_principal_kind(kind)
                && !subject.trim().is_empty()
                && subject.len() <= 512
                && !subject.chars().any(char::is_control)
        }
        _ => false,
    };
    let ceilings = [
        (record.maximum_input_tokens, maximum.input_tokens),
        (record.maximum_output_tokens, maximum.output_tokens),
        (record.maximum_tool_units, maximum.tool_units),
        (record.maximum_image_units, maximum.image_units),
        (record.maximum_cost_microunits, maximum.cost_microunits),
        (record.maximum_runs, maximum.runs),
    ];
    record.id != uuid::Uuid::nil()
        && record.row_version >= 0
        && record.updated_at > 0
        && valid_scope(&scope)
        && record.scope_key == crate::ai_scope_key(&scope)
        && principal_is_valid
        && matches!(
            record.interval_kind.as_str(),
            "minute" | "hour" | "day" | "month" | "lifetime"
        )
        && ceilings.iter().any(|(value, _)| value.is_some())
        && ceilings.into_iter().all(|(value, maximum)| {
            value.is_none_or(|value| u64::try_from(value).is_ok_and(|value| value <= maximum))
        })
}

fn valid_scope(scope: &AiScope) -> bool {
    !scope.kind.trim().is_empty()
        && scope.kind.len() <= 128
        && !scope.kind.chars().any(char::is_control)
        && !scope.id.trim().is_empty()
        && scope.id.len() <= 512
        && !scope.id.chars().any(char::is_control)
        && scope.tenant_id.as_ref().is_none_or(|tenant| {
            !tenant.trim().is_empty()
                && tenant.len() <= 512
                && !tenant.chars().any(char::is_control)
        })
}

pub(super) fn valid_principal_kind(kind: &str) -> bool {
    kind == "user"
        || kind.strip_prefix("api_token:").is_some_and(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'-')
                })
        })
}

fn invalid_pricing_policy_count(
    policies: &[AiPricingPolicyRecord],
    audits: &[AiAuditEventRecord],
    limits: AiPricingCatalogManagementLimits,
) -> u64 {
    let mut invalid = BTreeSet::new();
    let mut routes = BTreeMap::<(&str, &str, &str), Vec<uuid::Uuid>>::new();
    let mut policy_by_reference = BTreeMap::new();
    for policy in policies {
        policy_by_reference.insert(policy.version_reference.as_str(), policy);
        routes
            .entry((
                policy.scope_key.as_str(),
                policy.provider_kind.as_str(),
                policy.provider_model.as_str(),
            ))
            .or_default()
            .push(policy.id);
        if crate::orm_pricing::validate_restored_pricing_record(policy, limits).is_err() {
            invalid.insert(policy.id);
        }
    }
    for ids in routes
        .values()
        .filter(|ids| ids.len() > limits.maximum_versions_per_route())
    {
        invalid.extend(ids.iter().copied());
    }

    let mut audits_by_reference = BTreeMap::<&str, Vec<&AiAuditEventRecord>>::new();
    let mut orphan_or_malformed_audits = 0_u64;
    for audit in audits {
        audits_by_reference
            .entry(audit.resource_reference.as_str())
            .or_default()
            .push(audit);
        if !policy_by_reference.contains_key(audit.resource_reference.as_str()) {
            orphan_or_malformed_audits += 1;
        }
    }
    for policy in policies {
        let linked = audits_by_reference
            .get(policy.version_reference.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        if linked.len() != 1 || !valid_pricing_creation_audit(linked[0], policy) {
            invalid.insert(policy.id);
        }
    }
    (invalid.len() as u64).saturating_add(orphan_or_malformed_audits)
}

fn valid_pricing_creation_audit(
    audit: &AiAuditEventRecord,
    policy: &AiPricingPolicyRecord,
) -> bool {
    audit.id != uuid::Uuid::nil()
        && audit.actor_principal_kind == policy.created_by_principal_kind
        && audit.actor_subject == policy.created_by_subject
        && audit.action == "ai.pricing_policy.create"
        && audit.resource_kind == "pricing_policy"
        && audit.resource_reference == policy.version_reference
        && audit.outcome == "allowed"
        && audit.reason_code == "immutable_pricing_version_created"
        && uuid::Uuid::parse_str(&audit.correlation_id).is_ok_and(|id| !id.is_nil())
        && audit.causation_id.is_none()
        && audit.policy_version.is_none()
        && audit.created_at >= policy.created_at
}
