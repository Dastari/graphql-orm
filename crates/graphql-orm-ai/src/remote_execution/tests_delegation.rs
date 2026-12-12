use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agql_auth::{Clock, ResolvedPrincipal};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests_support::{
    AllowTools, ExactGeneratedIssuer, Resolver, RevocableResolver, fixture,
    generated_query_catalog, static_binding,
};
use super::{
    AiRemoteAuthenticatedGraphqlAdapter, AiRemoteGraphqlCapabilityKind,
    AiRemoteGraphqlDelegationRequest, AiRemoteGraphqlExecutionLimits,
    AiRemoteGraphqlOperationPolicy,
};
use crate::{
    AiRegisteredToolExecutionBinding, AiRunId, AiScope, AiToolCallId, AiToolDescriptor,
    AiToolOperationKind, GraphqlInvocationContext, GraphqlOperationContract,
    GraphqlRequestContextFactory, ToolExecutionError, ToolGraphqlRequest,
};

#[tokio::test]
async fn bridge_mints_exact_ephemeral_authority_for_private_route() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let adapter = Arc::new(AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport.clone(),
        clock,
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits should validate"),
    ));
    let mut targets = crate::GraphqlExecutionTargetRegistry::new();
    targets.register(target).expect("target should register");
    let bridge = crate::AuthenticatedToolBridge::new(
        Arc::new(Resolver {
            principal: principal.clone(),
            now: OffsetDateTime::from_unix_timestamp(2_000_000_000)
                .expect("test time should validate"),
        }),
        Arc::new(AllowTools),
        adapter.clone(),
        adapter,
        targets,
    );
    let (response, authorization) = bridge
        .execute(&principal.reference(), &descriptor, request)
        .await
        .expect("private remote bridge should execute");
    assert_eq!(response.data, json!({"recordId": "54"}));
    assert_eq!(authorization.policy_version, "policy-v1");
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    assert_eq!(issuer.hashes.lock().expect("hashes should lock").len(), 1);
    let bindings = issuer.bindings.lock().expect("bindings should lock");
    assert_eq!(bindings.len(), 1);
    assert_eq!(
        bindings[0].kind(),
        AiRemoteGraphqlCapabilityKind::StaticOperation
    );
    assert_eq!(bindings[0].capability_id().as_str(), "records.remote_read");
    assert_eq!(
        bindings[0].capability_fingerprint(),
        bindings[0].compiled_tool_fingerprint()
    );
    assert_eq!(bindings[0].operation_kind(), AiToolOperationKind::Query);
    assert!(bindings[0].generated_target_id().is_none());
}

#[tokio::test]
async fn generated_query_delegation_is_exact_and_name_conventions_grant_nothing() {
    let (principal, mut target, _static_descriptor, _static_request, _, transport, clock) =
        fixture();
    let (semantics, catalog) = generated_query_catalog();
    let capability = catalog
        .capabilities()
        .next()
        .expect("one generated query should compile");
    target.schema_fingerprint = catalog.finished_schema_fingerprint().to_owned();
    let compiled = capability
        .compile(json!({
            "arguments": {"recordId": "54"},
            "fields": {"recordId": true, "subject": true},
            "relationships": {}
        }))
        .expect("generated query plan should compile");
    let capability_id = capability.id().clone();
    let capability_fingerprint = capability.fingerprint().to_owned();
    let (descriptor, _disclosure, variables) = compiled.into_parts();
    let contract = descriptor
        .graphql_contract
        .clone()
        .expect("generated query should bind GraphQL");
    let request = ToolGraphqlRequest {
        document: descriptor.document.clone(),
        operation_name: contract.operation_name.clone(),
        contract,
        variables,
        invocation: GraphqlInvocationContext {
            run_id: AiRunId::new(),
            tool_call_id: AiToolCallId::new(),
            scope: AiScope::new("tenant", "tenant-1").with_tenant_id("tenant-1"),
            correlation_id: "generated-correlation".to_owned(),
            causation_id: "generated-causation".to_owned(),
            delegation_reference: Some("generated-grant-reference".to_owned()),
            idempotency_key: None,
        },
    };
    let registered = AiRegisteredToolExecutionBinding::generated_query(
        &capability_id,
        &capability_fingerprint,
        &descriptor,
        &request,
    )
    .expect("generated execution binding should validate");
    let issuer = Arc::new(ExactGeneratedIssuer {
        expected_capability_id: capability_id.clone(),
        expected_capability_fingerprint: capability_fingerprint.clone(),
        expected_root: "GeneratedRecord".to_owned(),
        calls: AtomicUsize::new(0),
    });
    let adapter = Arc::new(AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport.clone(),
        clock.clone(),
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits should validate"),
    ));
    let mut targets = crate::GraphqlExecutionTargetRegistry::new();
    targets
        .register(target.clone())
        .expect("target should register");
    let revoked = Arc::new(AtomicBool::new(false));
    let bridge = crate::AuthenticatedToolBridge::new(
        Arc::new(RevocableResolver {
            principal: principal.clone(),
            now: clock.now(),
            revoked: revoked.clone(),
        }),
        Arc::new(AllowTools),
        adapter.clone(),
        adapter.clone(),
        targets,
    );
    bridge
        .execute_generated_query(
            &principal.reference(),
            &capability_id,
            &capability_fingerprint,
            &descriptor,
            request.clone(),
        )
        .await
        .expect("exact generated query should reach the private route");
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    revoked.store(true, Ordering::SeqCst);
    assert!(matches!(
        bridge
            .execute_generated_query(
                &principal.reference(),
                &capability_id,
                &capability_fingerprint,
                &descriptor,
                request.clone(),
            )
            .await,
        Err(ToolExecutionError::Reauthorization)
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

    let resolved = ResolvedPrincipal::new(principal.reference(), principal, clock.now())
        .expect("principal should resolve");
    let delegation = AiRemoteGraphqlDelegationRequest::build(
        &resolved,
        &target,
        &registered,
        &request,
        clock.now() + Duration::seconds(30),
        AiRemoteGraphqlOperationPolicy::QueriesOnly,
    )
    .expect("exact generated delegation should build");
    let binding = delegation.capability_binding();
    assert_eq!(
        binding.kind(),
        AiRemoteGraphqlCapabilityKind::GeneratedQuery
    );
    assert_eq!(binding.capability_id(), &capability_id);
    assert_eq!(binding.capability_fingerprint(), capability_fingerprint);
    assert_eq!(
        binding.generated_semantic_catalog_fingerprint(),
        Some(semantics.fingerprint.as_str())
    );
    assert_eq!(
        binding.generated_semantic_operation_fingerprint(),
        Some(semantics.operations[0].fingerprint.as_str())
    );
    assert_eq!(binding.generated_root_field(), Some("GeneratedRecord"));
    assert_eq!(
        binding.generated_semantic_fingerprint_algorithm(),
        request
            .contract
            .semantic_operation()
            .map(|semantic| semantic.fingerprint_algorithm())
    );

    let encoded = serde_json::to_value(&delegation)
        .expect("delegation request should serialize without protected content");
    let original_hash = delegation.stable_hash();
    let mut cross_kind = encoded.clone();
    cross_kind["capability_binding"]["kind"] = json!("static_operation");
    assert!(
        serde_json::from_value::<AiRemoteGraphqlDelegationRequest>(cross_kind).is_err(),
        "a generated binding cannot be reinterpreted as a static operation"
    );
    for (field, replacement) in [
        ("operation_kind", json!("mutation")),
        ("capability_id", json!("generated-read.other")),
        (
            "capability_fingerprint",
            json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        ),
        (
            "compiled_tool_fingerprint",
            json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        ),
        ("target_id", json!("private-other")),
        (
            "finished_schema_fingerprint",
            json!("cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"),
        ),
        (
            "semantic_fingerprint_algorithm",
            json!("invented-semantic-fingerprint-v1"),
        ),
        (
            "semantic_catalog_fingerprint",
            json!("dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"),
        ),
        (
            "semantic_operation_fingerprint",
            json!("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"),
        ),
        ("root_field", json!("OtherRoot")),
    ] {
        let mut tampered = encoded.clone();
        tampered["capability_binding"][field] = replacement;
        let tampered: AiRemoteGraphqlDelegationRequest = serde_json::from_value(tampered)
            .expect("structurally valid tampered request should decode for rejection");
        assert_ne!(tampered.stable_hash(), original_hash, "{field}");
        assert!(
            !tampered
                .matches(
                    &target,
                    &registered,
                    &request,
                    AiRemoteGraphqlOperationPolicy::QueriesOnly
                )
                .expect("tampered comparison should remain safe")
        );
    }
    let serialized = serde_json::to_string(&delegation)
        .expect("delegation request should serialize for safe audit");
    let debug = format!("{delegation:?}");
    for forbidden in [
        "exact-generated-authority",
        "bearer",
        "roles",
        "scopes",
        "prompt",
        "provider_secret",
        "resolver_data",
    ] {
        assert!(!serialized.contains(forbidden));
        assert!(!debug.contains(forbidden));
    }

    let invented_document =
        "query AiQuery_invented { GeneratedRecord(recordId: \"54\") { recordId } }";
    let invented_contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        "AiQuery_invented",
        invented_document,
        "invented-projection",
        "invented-disclosure",
    )
    .expect("invented static contract should be structurally valid");
    let invented_descriptor = AiToolDescriptor::new(
        "records.invented_dynamic_name",
        "An invented dynamic-looking static operation.",
        AiToolOperationKind::Query,
        invented_document,
        json!({"type": "object", "additionalProperties": false}),
    )
    .expect("invented descriptor should be structurally valid")
    .with_result_projection("invented-projection")
    .with_graphql_contract(invented_contract.clone());
    let invented_request = ToolGraphqlRequest {
        document: invented_document.to_owned(),
        operation_name: "AiQuery_invented".to_owned(),
        contract: invented_contract,
        variables: json!({}),
        invocation: request.invocation,
    };
    let invented_binding = static_binding(&invented_descriptor, &invented_request);
    assert!(matches!(
        adapter
            .build_registered(&resolved, &target, &invented_binding, &invented_request,)
            .await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 2);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
}
