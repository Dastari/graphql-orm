use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agql_auth::{Clock, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    GraphqlOperationCatalog, GraphqlOperationKind, GraphqlSemanticCatalog,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests_support::{Resolver, fixture, generated_query_catalog, static_binding};
use super::{
    AiRemoteAuthenticatedGraphqlAdapter, AiRemoteGraphqlAuthority, AiRemoteGraphqlCapabilityKind,
    AiRemoteGraphqlExecutionLimits, AiRemoteGraphqlOperationPolicy, AiRemoteGraphqlTransport,
};
use crate::{
    AiRegisteredToolExecutionBinding, AiScope, AiToolAuthorizationDecision,
    AiToolAuthorizationPolicy, AiToolCallId, AiToolDescriptor, AiToolOperationKind,
    AuthenticatedGraphqlExecutor, GraphqlExecutionTarget, GraphqlExecutionTargetId,
    GraphqlOperationContract, GraphqlRequestContextFactory, ToolExecutionError, ToolGraphqlRequest,
    ToolGraphqlResponse,
};

#[tokio::test]
async fn remote_capability_binding_rejects_non_read_operations_before_issuance() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport.clone(),
        clock,
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits should validate"),
    );
    let resolved = ResolvedPrincipal::new(
        principal.reference(),
        principal,
        OffsetDateTime::from_unix_timestamp(2_000_000_000).expect("test time should validate"),
    )
    .expect("principal should resolve");
    for operation_kind in [
        AiToolOperationKind::Mutation,
        AiToolOperationKind::Subscription,
    ] {
        let non_read = AiToolDescriptor::new(
            descriptor.id.as_str(),
            descriptor.description.clone(),
            operation_kind,
            descriptor.document.clone(),
            descriptor.argument_schema.clone(),
        )
        .expect("non-read descriptor should remain structurally valid")
        .with_result_projection(descriptor.result_projection.clone())
        .with_graphql_contract(request.contract.clone());
        let binding = static_binding(&non_read, &request);
        assert!(matches!(
            adapter
                .build_registered(&resolved, &target, &binding, &request)
                .await,
            Err(ToolExecutionError::StaleContract)
        ));
    }

    let (query_semantics, _) = generated_query_catalog();
    let mutation_semantics = GraphqlSemanticCatalog::compose_with_custom(
        query_semantics.entities.iter().cloned(),
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            "ChangeRecord",
            "Change one reviewed application record.",
            Vec::new(),
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("test mutation semantics should validate")],
    )
    .expect("test mutation catalogue should validate");
    let mutation_document = "mutation AiMutation_test { ChangeRecord { recordId subject } }";
    let mutation_contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        "AiMutation_test",
        mutation_document,
        "mutation-projection",
        "mutation-disclosure",
    )
    .expect("mutation contract should validate")
    .with_semantic_operation_kind(
        &mutation_semantics,
        GraphqlOperationKind::Mutation,
        "ChangeRecord",
        mutation_document,
    )
    .expect("mutation semantic binding should validate");
    let mutation_descriptor = AiToolDescriptor::new(
        "generated-mutation.test",
        "A generated mutation which remote read delegation must reject.",
        AiToolOperationKind::Mutation,
        mutation_document,
        json!({"type": "object", "additionalProperties": false}),
    )
    .expect("generated mutation descriptor should validate")
    .with_result_projection("mutation-projection")
    .with_graphql_contract(mutation_contract.clone());
    let mutation_request = ToolGraphqlRequest {
        document: mutation_document.to_owned(),
        operation_name: "AiMutation_test".to_owned(),
        contract: mutation_contract,
        variables: json!({}),
        invocation: request.invocation.clone(),
    };
    let mutation_binding = AiRegisteredToolExecutionBinding::generated_mutation(
        &mutation_descriptor.id,
        &"a".repeat(64),
        &mutation_descriptor,
        &mutation_request,
    )
    .expect("generated mutation binding should validate internally");
    assert!(matches!(
        adapter
            .build_registered(&resolved, &target, &mutation_binding, &mutation_request,)
            .await,
        Err(ToolExecutionError::StaleContract)
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 0);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

    let adapter = adapter
        .with_operation_policy(AiRemoteGraphqlOperationPolicy::RegisteredQueriesAndMutations);
    let context = adapter
        .build_registered(&resolved, &target, &mutation_binding, &mutation_request)
        .await
        .expect("explicit mutation policy should admit exact generated mutation");
    {
        let bindings = issuer.bindings.lock().expect("bindings lock");
        let binding = bindings.last().expect("issued binding");
        assert_eq!(
            binding.kind(),
            AiRemoteGraphqlCapabilityKind::GeneratedMutation
        );
        assert_eq!(binding.operation_kind(), AiToolOperationKind::Mutation);
        assert_eq!(binding.generated_root_field(), Some("ChangeRecord"));
        assert_eq!(binding.capability_fingerprint(), "a".repeat(64));
        assert_eq!(
            serde_json::to_value(binding).expect("serialize")["kind"],
            "generated_mutation"
        );
    }
    adapter
        .execute(context, mutation_request)
        .await
        .expect("exact mutation transport");
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn opted_in_static_mutations_bind_actual_document_and_selected_operation() {
    let (principal, target, descriptor, mut request, issuer, transport, clock) = fixture();
    request.document =
        "mutation ChangeRecord($recordId: ID!) { changeRecord(id: $recordId) { recordId } }"
            .to_owned();
    request.operation_name = "ChangeRecord".to_owned();
    request.contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        &request.operation_name,
        &request.document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("mutation contract");
    let descriptor = AiToolDescriptor::new(
        "records.change",
        "Change one reviewed record",
        AiToolOperationKind::Mutation,
        &request.document,
        descriptor.argument_schema.clone(),
    )
    .expect("mutation descriptor")
    .with_result_projection("projection-v1")
    .with_graphql_contract(request.contract.clone());
    let binding = static_binding(&descriptor, &request);
    let resolved = ResolvedPrincipal::new(principal.reference(), principal, clock.now())
        .expect("principal should resolve");
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport.clone(),
        clock.clone(),
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits"),
    );
    assert!(matches!(
        adapter
            .build_registered(&resolved, &target, &binding, &request)
            .await,
        Err(ToolExecutionError::StaleContract)
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 0);
    let adapter = adapter
        .with_operation_policy(AiRemoteGraphqlOperationPolicy::RegisteredQueriesAndMutations);
    for tamper in 0..7 {
        let context = adapter
            .build_registered(&resolved, &target, &binding, &request)
            .await
            .expect("mutation admitted");
        let mut changed = request.clone();
        match tamper {
            0 => changed.document = "mutation ChangeRecord { deleteAllRecords }".to_owned(),
            1 => changed.operation_name = "OtherMutation".to_owned(),
            2 => changed.variables = json!({"recordId": "55"}),
            3 => changed.invocation.tool_call_id = AiToolCallId::new(),
            4 => changed.invocation.idempotency_key = Some("other-effect".to_owned()),
            5 => changed.contract.schema_fingerprint = "other-schema".to_owned(),
            _ => {
                changed.contract.target_id =
                    GraphqlExecutionTargetId::parse("other-target").expect("target")
            }
        }
        assert!(
            adapter.execute(context, changed).await.is_err(),
            "tamper {tamper}"
        );
    }
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    for operation_kind in [
        AiToolOperationKind::Query,
        AiToolOperationKind::Subscription,
    ] {
        let mislabeled = AiToolDescriptor::new(
            descriptor.id.as_str(),
            descriptor.description.clone(),
            operation_kind,
            &request.document,
            descriptor.argument_schema.clone(),
        )
        .expect("structural descriptor")
        .with_result_projection("projection-v1")
        .with_graphql_contract(request.contract.clone());
        assert!(matches!(
            adapter
                .build_registered(
                    &resolved,
                    &target,
                    &static_binding(&mislabeled, &request),
                    &request
                )
                .await,
            Err(ToolExecutionError::StaleContract)
        ));
    }
    let context = adapter
        .build_registered(&resolved, &target, &binding, &request)
        .await
        .expect("mutation admitted");
    let duplicate = context.clone();
    let (first, second) = tokio::join!(
        adapter.execute(context, request.clone()),
        adapter.execute(duplicate, request.clone()),
    );
    assert!(
        first.is_ok() ^ second.is_ok(),
        "only one concurrent mutation may execute"
    );
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    {
        let issued = issuer.bindings.lock().expect("bindings");
        assert!(issued.iter().all(
            |b| b.kind() == AiRemoteGraphqlCapabilityKind::StaticOperation
                && b.operation_kind() == AiToolOperationKind::Mutation
        ));
    }

    let context = adapter
        .build_registered(&resolved, &target, &binding, &request)
        .await
        .expect("mutation admitted");
    let read_only = adapter.with_operation_policy(AiRemoteGraphqlOperationPolicy::QueriesOnly);
    assert!(matches!(
        read_only.execute(context, request).await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_mutation_transport_cannot_be_retried_with_cloned_context() {
    struct FailedTransport(AtomicUsize);
    #[async_trait]
    impl AiRemoteGraphqlTransport for FailedTransport {
        async fn execute(
            &self,
            _: &GraphqlExecutionTarget,
            _: &AiRemoteGraphqlAuthority,
            _: ToolGraphqlRequest,
        ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(ToolExecutionError::Authorization)
        }
    }
    let (principal, target, descriptor, mut request, issuer, _, clock) = fixture();
    request.document = request.document.replacen("query ", "mutation ", 1);
    request.contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        &request.operation_name,
        &request.document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("mutation contract");
    let descriptor = AiToolDescriptor::new(
        "records.change",
        "Change one reviewed record",
        AiToolOperationKind::Mutation,
        &request.document,
        descriptor.argument_schema,
    )
    .expect("mutation descriptor")
    .with_result_projection("projection-v1")
    .with_graphql_contract(request.contract.clone());
    let resolved =
        ResolvedPrincipal::new(principal.reference(), principal, clock.now()).expect("principal");
    let transport = Arc::new(FailedTransport(AtomicUsize::new(0)));
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer,
        transport.clone(),
        clock,
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits"),
    )
    .with_operation_policy(AiRemoteGraphqlOperationPolicy::RegisteredQueriesAndMutations);
    let context = adapter
        .build_registered(
            &resolved,
            &target,
            &static_binding(&descriptor, &request),
            &request,
        )
        .await
        .expect("context");
    let retry = context.clone();
    assert!(adapter.execute(context, request.clone()).await.is_err());
    assert!(adapter.execute(retry, request).await.is_err());
    assert_eq!(transport.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn current_one_shot_requirement_blocks_automatic_and_changed_approved_execution() {
    struct TighteningPolicy(AtomicBool);
    #[async_trait]
    impl AiToolAuthorizationPolicy for TighteningPolicy {
        async fn authorize(
            &self,
            _: &ResolvedPrincipal,
            _: &AiScope,
            _: &AiToolDescriptor,
            _: &serde_json::Value,
        ) -> AiToolAuthorizationDecision {
            if self.0.load(Ordering::SeqCst) {
                AiToolAuthorizationDecision::require_one_shot("review", "policy-v1", "state-v1")
            } else {
                AiToolAuthorizationDecision::allow("allowed", "policy-v1", "state-v1")
            }
        }
    }
    let (principal, target, descriptor, mut request, issuer, transport, clock) = fixture();
    request.document = request.document.replacen("query ", "mutation ", 1);
    request.contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        &request.operation_name,
        &request.document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("mutation contract");
    let descriptor = AiToolDescriptor::new(
        "records.change",
        "Change one reviewed record",
        AiToolOperationKind::Mutation,
        &request.document,
        descriptor.argument_schema,
    )
    .expect("mutation descriptor")
    .with_result_projection("projection-v1")
    .with_graphql_contract(request.contract.clone());
    let adapter = Arc::new(
        AiRemoteAuthenticatedGraphqlAdapter::new(
            issuer.clone(),
            transport.clone(),
            clock.clone(),
            AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
                .expect("limits"),
        )
        .with_operation_policy(AiRemoteGraphqlOperationPolicy::RegisteredQueriesAndMutations),
    );
    let mut targets = crate::GraphqlExecutionTargetRegistry::new();
    targets.register(target).expect("target");
    let policy = Arc::new(TighteningPolicy(AtomicBool::new(true)));
    let bridge = crate::AuthenticatedToolBridge::new(
        Arc::new(Resolver {
            principal: principal.clone(),
            now: clock.now(),
        }),
        policy.clone(),
        adapter.clone(),
        adapter,
        targets,
    );
    let (_, decision) = bridge
        .preauthorize(&principal.reference(), &descriptor, &request)
        .await
        .expect("preauthorization");
    assert_eq!(
        decision.approval_requirement(),
        crate::AiApprovalRule::OneShot
    );
    assert!(matches!(
        bridge
            .execute(&principal.reference(), &descriptor, request.clone())
            .await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 0);
    bridge
        .execute_bound(
            &principal.reference(),
            &descriptor,
            request.clone(),
            "policy-v1",
            "state-v1",
            Some(crate::AiApprovalRule::OneShot),
        )
        .await
        .expect("fresh exact approved decision");
    policy.0.store(false, Ordering::SeqCst);
    assert!(matches!(
        bridge
            .execute_bound(
                &principal.reference(),
                &descriptor,
                request.clone(),
                "policy-v1",
                "state-v1",
                Some(crate::AiApprovalRule::OneShot)
            )
            .await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    bridge
        .execute(&principal.reference(), &descriptor, request)
        .await
        .expect("ordinary allowed decision");
    assert_eq!(transport.calls.load(Ordering::SeqCst), 2);
}
