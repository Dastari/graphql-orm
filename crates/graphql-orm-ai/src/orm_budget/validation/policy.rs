//! Budget policy applicability, scope integrity, and capacity limit checks.

use super::super::records::checked_add;
use crate::persistence::AiBudgetPolicyRecord;
use crate::{AiBudgetAmounts, AiError, AiScope};

pub(in crate::orm_budget) fn policy_applies(
    policy: &AiBudgetPolicyRecord,
    scope: &AiScope,
    principal_kind: &str,
    principal_subject: &str,
) -> bool {
    policy_scope_integrity(policy, scope)
        && policy
            .principal_kind
            .as_deref()
            .is_none_or(|kind| kind == principal_kind)
        && policy
            .principal_subject
            .as_deref()
            .is_none_or(|subject| subject == principal_subject)
}

pub(in crate::orm_budget) fn policy_scope_integrity(
    policy: &AiBudgetPolicyRecord,
    scope: &AiScope,
) -> bool {
    policy.scope_key
        == crate::ai_scope_key(&AiScope {
            kind: policy.scope_kind.clone(),
            id: policy.scope_id.clone(),
            tenant_id: policy.tenant_id.clone(),
        })
        && policy.scope_kind == scope.kind
        && policy.scope_id == scope.id
        && (policy.tenant_id.is_none() || policy.tenant_id == scope.tenant_id)
}

pub(in crate::orm_budget) fn validate_policy_capacity(
    policy: &AiBudgetPolicyRecord,
    reserved: AiBudgetAmounts,
    committed: AiBudgetAmounts,
) -> Result<(), AiError> {
    let total = checked_add(reserved, committed)?;
    let limits = [
        (policy.maximum_input_tokens, total.input_tokens),
        (policy.maximum_output_tokens, total.output_tokens),
        (policy.maximum_tool_units, total.tool_units),
        (policy.maximum_image_units, total.image_units),
        (policy.maximum_cost_microunits, total.cost_microunits),
        (policy.maximum_runs, total.runs),
    ];
    let mut has_limit = false;
    for (maximum, value) in limits {
        if let Some(maximum) = maximum {
            has_limit = true;
            let maximum = u64::try_from(maximum).map_err(|_| {
                AiError::InvalidConfiguration("negative AI budget policy limit".to_owned())
            })?;
            if value > maximum {
                return Err(AiError::BudgetDenied);
            }
        }
    }
    if !has_limit {
        return Err(AiError::InvalidConfiguration(
            "AI budget policy has no ceiling".to_owned(),
        ));
    }
    Ok(())
}
