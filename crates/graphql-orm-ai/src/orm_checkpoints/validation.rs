use agql_auth::PrincipalReferenceKind;
use uuid::Uuid;

use crate::persistence::{AiBudgetReservationRecord, AiSessionRecord};
use crate::{AiError, AiRunLease, AiScope};

pub(super) fn enforce_size(value: &serde_json::Value, maximum: usize) -> Result<(), AiError> {
    if serde_json::to_vec(value)
        .map_err(|_| AiError::PersistenceFailed)?
        .len()
        > maximum
    {
        return Err(AiError::InvalidInput(
            "coordinator checkpoint exceeds deployment limit".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn canonical_json_hash(value: &serde_json::Value) -> Result<String, AiError> {
    Ok(graphql_orm_ai_tool_profiles::canonical_json_hash(value))
}

pub(super) const fn classification_value(value: crate::DataClassification) -> &'static str {
    match value {
        crate::DataClassification::Public => "public",
        crate::DataClassification::Internal => "internal",
        crate::DataClassification::Confidential => "confidential",
        crate::DataClassification::Restricted => "restricted",
        crate::DataClassification::Secret => "secret",
    }
}

pub(super) fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = principal_reference_kind(lease.principal_reference());
    if session.id != lease.session_id().0
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_kind
        || session.owner_subject != lease.principal_reference().subject
        || session.scope_kind != scope.kind
        || session.scope_id != scope.id
        || session.tenant_id != scope.tenant_id
        || lease
            .principal_reference()
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| scope.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn principal_reference_kind(reference: &agql_auth::PrincipalReference) -> String {
    match &reference.kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn checkpoint_budget_matches(
    budget: &AiBudgetReservationRecord,
    lease: &AiRunLease,
    attempt_id: Uuid,
    lease_generation: i64,
    scope: &AiScope,
    principal_kind: &str,
    provider_kind: &str,
    provider_model: &str,
) -> bool {
    budget.session_id == lease.session_id().0
        && budget.run_id == lease.run_id().0
        && budget.attempt_id == attempt_id
        && budget.lease_generation == lease_generation
        && budget.scope_kind == scope.kind
        && budget.scope_id == scope.id
        && budget.tenant_id == scope.tenant_id
        && budget.principal_kind == principal_kind
        && budget.principal_subject == lease.principal_reference().subject
        && budget.provider_kind == provider_kind
        && budget.provider_model == provider_model
        && !budget.pricing_policy_version.trim().is_empty()
        && budget.state == "committed"
        && budget.reserved_input_tokens >= 0
        && budget.reserved_output_tokens >= 0
        && budget.reserved_tool_units >= 0
        && budget.reserved_image_units >= 0
        && budget.reserved_cost_microunits >= 0
        && budget.reserved_runs == 1
        && matches!(
            (
                budget.actual_input_tokens,
                budget.actual_cached_input_tokens,
                budget.actual_output_tokens,
                budget.actual_tool_units,
                budget.actual_image_units,
                budget.actual_cost_microunits,
                budget.actual_runs,
            ),
            (
                Some(input),
                Some(cached),
                Some(output),
                Some(tools),
                Some(images),
                Some(cost),
                Some(1),
            ) if input >= 0
                && cached >= 0
                && cached <= input
                && output >= 0
                && tools >= 0
                && images >= 0
                && cost >= 0
        )
        && budget.reconciled_at.is_some()
}

pub(super) fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

#[cfg(test)]
mod canonical_argument_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn checkpoint_argument_hash_matches_tool_hash_with_preserved_insertion_order() {
        let mut nested = serde_json::Map::new();
        nested.insert("z".to_owned(), json!(2));
        nested.insert("a".to_owned(), json!(1));
        let mut first = serde_json::Map::new();
        first.insert("z".to_owned(), json!([3, 4]));
        first.insert("a".to_owned(), serde_json::Value::Object(nested));
        let first = serde_json::Value::Object(first);
        let reordered = json!({"a": {"a": 1, "z": 2}, "z": [3, 4]});
        assert_eq!(
            canonical_json_hash(&first).unwrap(),
            canonical_json_hash(&reordered).unwrap()
        );
        assert_eq!(
            canonical_json_hash(&first).unwrap(),
            crate::orm_tools::canonical_json_hash(&first).unwrap()
        );
        assert_ne!(
            canonical_json_hash(&first).unwrap(),
            canonical_json_hash(&json!({"a": {"a": 1, "z": 2}, "z": [4, 3]})).unwrap(),
            "array order remains significant"
        );
    }
}
