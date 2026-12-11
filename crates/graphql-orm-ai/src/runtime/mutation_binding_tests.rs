//! Unit tests for static and dynamic mutation approval-binding matching.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::mutation_capabilities::approved_prepared_mutation_matches;
use super::tool_execution::approved_static_request_matches;
use super::types::AiPreparedGraphqlMutation;
use crate::{
    AiApprovalBinding, AiApprovalGrant, AiApprovalId, AiApprovalRule, AiApprovalState,
    AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, AiRunId, AiScope, AiSessionId,
    AiToolCallId, AiToolDescriptor, AiToolOperationKind, AiToolRisk, ConsumedAiApproval,
    DataClassification, GraphqlExecutionTargetId, GraphqlInvocationContext,
    GraphqlOperationContract, ToolGraphqlRequest, ToolMaturity,
};

const CAPABILITY_FINGERPRINT: &str =
    "1111111111111111111111111111111111111111111111111111111111111111";

fn operation(field: &str) -> GraphqlOperationContract {
    let document = format!("mutation {field} {{ {field} }}");
    GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("test target should validate"),
        "2222222222222222222222222222222222222222222222222222222222222222",
        field,
        &document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("test operation should validate")
}

fn prepared(operation: GraphqlOperationContract) -> AiPreparedGraphqlMutation {
    let document = format!(
        "mutation {} {{ {} }}",
        operation.operation_name, operation.operation_name
    );
    let descriptor = AiToolDescriptor::new(
        "inventory.mutation.update",
        "Update one inventory record.",
        AiToolOperationKind::Mutation,
        document.clone(),
        json!({"type": "object", "additionalProperties": false}),
    )
    .expect("test descriptor should validate")
    .with_graphql_contract(operation.clone())
    .with_maturity(ToolMaturity::SupervisedWrite)
    .with_risk(AiToolRisk::NonIdempotentWrite, AiApprovalRule::OneShot)
    .with_idempotent(false);
    let request = ToolGraphqlRequest {
        document,
        operation_name: operation.operation_name.clone(),
        contract: operation,
        variables: json!({}),
        invocation: GraphqlInvocationContext {
            run_id: AiRunId(Uuid::new_v4()),
            tool_call_id: AiToolCallId::new(),
            scope: AiScope::new("tenant", "runtime-mutation-binding"),
            correlation_id: "runtime-mutation-binding".to_owned(),
            causation_id: "runtime-mutation-binding".to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        },
    };
    AiPreparedGraphqlMutation {
        execution_policy: AiMutationExecutionPolicy::ApprovalRequired,
        capability_fingerprint: CAPABILITY_FINGERPRINT.to_owned(),
        plan_fingerprint: "3333333333333333333333333333333333333333333333333333333333333333"
            .to_owned(),
        argument_hash: crate::canonical_json_hash(&json!({"plan": "test"})),
        descriptor,
        disclosure_schema: AiDisclosureSchema::new(
            "test-v1",
            AiDisclosureShape::scalar(AiDisclosureRule::exportable(DataClassification::Public)),
        )
        .expect("test disclosure should validate"),
        request,
    }
}

fn binding(operation: GraphqlOperationContract) -> AiApprovalBinding {
    AiApprovalBinding {
        tool_call_id: AiToolCallId::new(),
        session_id: AiSessionId(Uuid::new_v4()),
        scope: AiScope::new("tenant", "runtime-mutation-binding"),
        tool_fingerprint: CAPABILITY_FINGERPRINT.to_owned(),
        argument_hash: "4444444444444444444444444444444444444444444444444444444444444444"
            .to_owned(),
        operation,
        principal_reference_fingerprint:
            "5555555555555555555555555555555555555555555555555555555555555555".to_owned(),
        delegated_actor_subject: None,
        delegation_reference: None,
        policy_version: "policy-v1".to_owned(),
        authorization_state_digest: "authority-v1".to_owned(),
        resources: Vec::new(),
        preview_hash: "6666666666666666666666666666666666666666666666666666666666666666".to_owned(),
        broker_origin: None,
    }
}

fn consumed(binding: &AiApprovalBinding) -> ConsumedAiApproval {
    let now = OffsetDateTime::now_utc();
    let grant = AiApprovalGrant {
        id: AiApprovalId::new(),
        binding_hash: binding.stable_hash(),
        approver_subject: "approver".to_owned(),
        state: AiApprovalState::Approved,
        approved_at: now - Duration::seconds(1),
        expires_at: now + Duration::minutes(5),
    };
    ConsumedAiApproval::new(
        grant
            .authorize(binding, now)
            .expect("test approval should authorize"),
        now,
    )
}

#[test]
fn static_approval_binds_exact_variables_principal_scope_and_call() {
    let reference: PrincipalReference = serde_json::from_value(json!({
        "kind": {"kind": "user_session"}, "subject": "owner", "session_id": "session-1"
    }))
    .expect("principal reference");
    let request = prepared(operation("UpdateInventory")).request;
    let mut exact = binding(request.contract.clone());
    exact.tool_call_id = request.invocation.tool_call_id;
    exact.argument_hash = crate::tools::canonical_json_digest(&request.variables);
    exact.principal_reference_fingerprint = AiApprovalBinding::principal_fingerprint(&reference);
    assert!(approved_static_request_matches(
        &reference, &request, &exact
    ));
    for change in 0..5 {
        let mut changed = request.clone();
        match change {
            0 => changed.variables = json!({"impact": "different"}),
            1 => changed.invocation.tool_call_id = AiToolCallId::new(),
            2 => changed.invocation.scope = AiScope::new("tenant", "different"),
            3 => changed.invocation.delegation_reference = Some("different-grant".to_owned()),
            _ => {
                let mut other = reference.clone();
                other.subject = "other-user".to_owned();
                assert!(!approved_static_request_matches(&other, &request, &exact));
                continue;
            }
        }
        assert!(
            !approved_static_request_matches(&reference, &changed, &exact),
            "change {change}"
        );
    }
}

#[test]
fn dynamic_approval_binds_exact_plan_capability_operation_and_principal() {
    let compiled_operation = operation("UpdateInventory");
    let prepared = prepared(compiled_operation.clone());
    let reference: PrincipalReference = serde_json::from_value(json!({
        "kind": {"kind": "user_session"}, "subject": "owner", "session_id": "session-1"
    }))
    .unwrap();
    let mut binding = binding(compiled_operation);
    binding.tool_call_id = prepared.request.invocation.tool_call_id;
    binding.argument_hash = prepared.argument_hash().to_owned();
    binding.principal_reference_fingerprint = AiApprovalBinding::principal_fingerprint(&reference);
    let approval = consumed(&binding);
    assert!(approved_prepared_mutation_matches(
        &reference, &prepared, &approval, &binding
    ));

    for change in 0..6 {
        let mut changed = self::prepared(operation("UpdateInventory"));
        changed.request = prepared.request.clone();
        let mut principal = reference.clone();
        match change {
            0 => changed.argument_hash = crate::canonical_json_hash(&json!({"plan": "changed"})),
            1 => changed.request.invocation.tool_call_id = AiToolCallId::new(),
            2 => changed.request.invocation.scope = AiScope::new("tenant", "other"),
            3 => principal.subject = "other".to_owned(),
            4 => changed.request.invocation.delegation_reference = Some("other".to_owned()),
            _ => principal.actor_subject = Some("other".to_owned()),
        }
        assert!(
            !approved_prepared_mutation_matches(&principal, &changed, &approval, &binding),
            "change {change}"
        );
    }

    let mut swapped_capability = binding.clone();
    swapped_capability.tool_fingerprint =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned();
    let swapped_approval = consumed(&swapped_capability);
    assert!(!approved_prepared_mutation_matches(
        &reference,
        &prepared,
        &swapped_approval,
        &swapped_capability,
    ));

    let mut swapped_operation = binding.clone();
    swapped_operation.operation = operation("DeleteInventory");
    let swapped_approval = consumed(&swapped_operation);
    assert!(!approved_prepared_mutation_matches(
        &reference,
        &prepared,
        &swapped_approval,
        &swapped_operation,
    ));
}
