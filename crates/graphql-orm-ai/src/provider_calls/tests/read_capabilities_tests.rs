//! Plan admission of static and generated read capabilities.

use super::*;

#[tokio::test]
async fn one_custom_tool_definition_still_requires_parallel_rule_capability() {
    let fixture = fixture(Vec::new()).await;
    let plan = tool_plan(&fixture);
    assert_eq!(plan.request.tools.len(), 1);

    let mut constraints = test_rules(fixture.scope.clone()).constraints().clone();
    constraints.allowed_provider_capabilities = Some(BTreeSet::from([
        AiRuleProviderCapability::Streaming,
        AiRuleProviderCapability::CustomTools,
    ]));
    let without_parallel = AiAgentRuleResolution::new(
        AiResolvedRuleSet::new(fixture.scope.clone(), constraints.clone(), Vec::new())
            .expect("test rules should validate"),
        OffsetDateTime::now_utc(),
    )
    .expect("test rule resolution should validate");
    assert!(matches!(
        plan.project_rule_usage(&without_parallel, AiRuleRunUsage::default(), false),
        Err(AiError::EgressDenied)
    ));

    constraints
        .allowed_provider_capabilities
        .as_mut()
        .expect("test allowlist should exist")
        .insert(AiRuleProviderCapability::ParallelToolCalls);
    let with_parallel = AiAgentRuleResolution::new(
        AiResolvedRuleSet::new(fixture.scope, constraints, Vec::new())
            .expect("test rules should validate"),
        OffsetDateTime::now_utc(),
    )
    .expect("test rule resolution should validate");
    plan.project_rule_usage(&with_parallel, AiRuleRunUsage::default(), false)
        .expect("both custom-tool capabilities should permit the estimate");
}

#[tokio::test]
async fn retained_dynamic_tools_and_governed_web_search_share_one_plan() {
    let fixture = fixture(Vec::new()).await;
    let plan = dynamic_web_search_plan(&fixture, 2);
    let resolution =
        AiAgentRuleResolution::new(test_rules(fixture.scope.clone()), OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    plan.project_rule_usage(&resolution, AiRuleRunUsage::default(), false)
        .expect("the combined tool and hosted-search estimate should fit current rules");

    crate::AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
        plan,
        crate::AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::ManagedProvider,
            "test_inference",
            "none",
            "egress-v1",
        )
        .expect("test result-egress route should validate"),
        resolution.rules().clone(),
        false,
    )
    .expect("governed hosted search should coexist with retained dynamic tools");
}

#[tokio::test]
async fn mixed_read_plan_classifies_each_definition_without_policy_fallthrough() {
    let fixture = fixture(Vec::new()).await;
    let plan = mixed_read_plan(&fixture);
    assert_eq!(plan.request.tools.len(), 2);
    assert_eq!(plan.tool_rule_bindings.len(), 2);
    assert!(plan.tool_rule_bindings.iter().all(|binding| {
        binding.maturity == ToolMaturity::ReadOnly && binding.approval == AiApprovalRule::None
    }));

    let definitions = mixed_read_definitions(&fixture);
    assert!(matches!(
        read_capability_plan_with(
            &fixture,
            definitions.clone(),
            &AiToolPolicySet::new(ToolMaturity::ReadOnly),
            &fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));
    let mut static_policy_with_generated_id = static_read_policy(&fixture);
    static_policy_with_generated_id.bind(AiToolPolicyBinding {
        tool_id: fixture
            .generated_query_id
            .clone()
            .expect("generated query ID should exist"),
        fingerprint: fixture
            .generated_query_fingerprint
            .clone()
            .expect("generated query fingerprint should exist"),
        enabled: true,
    });
    assert!(matches!(
        read_capability_plan_with(
            &fixture,
            definitions.clone(),
            &static_policy_with_generated_id,
            &AiGeneratedGraphqlTargetPolicySet::new(),
        ),
        Err(AiError::Forbidden)
    ));

    let mut unknown = definitions.clone();
    unknown[0].tool_id = "unregistered.read".to_owned();
    assert!(matches!(
        read_capability_plan_with(
            &fixture,
            unknown,
            &static_read_policy(&fixture),
            &fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));

    let mut kind_confused = definitions.clone();
    kind_confused[0].tool_id = definitions[1].tool_id.clone();
    assert!(matches!(
        read_capability_plan_with(
            &fixture,
            kind_confused,
            &static_read_policy(&fixture),
            &fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));

    let mut stale_static = definitions.clone();
    stale_static[0].fingerprint = "0".repeat(64);
    assert!(matches!(
        read_capability_plan_with(
            &fixture,
            stale_static,
            &static_read_policy(&fixture),
            &fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));

    let mut stale_generated = definitions;
    stale_generated[1].fingerprint = "f".repeat(64);
    assert!(matches!(
        read_capability_plan_with(
            &fixture,
            stale_generated,
            &static_read_policy(&fixture),
            &fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));

    let (query_semantics, query_catalog) = generated_query_catalog();
    let query_capability = query_catalog
        .capabilities()
        .next()
        .expect("one generated query should compile");
    for (schema_fingerprint, semantic_fingerprint) in [
        ("a".repeat(64), query_semantics.fingerprint.clone()),
        (
            query_catalog.finished_schema_fingerprint().to_owned(),
            "b".repeat(64),
        ),
    ] {
        let mut stale_target = AiGeneratedGraphqlTargetPolicySet::new();
        stale_target
            .bind(
                AiGeneratedGraphqlTargetPolicyBinding::new(
                    query_capability.target_id().clone(),
                    schema_fingerprint,
                    semantic_fingerprint,
                )
                .expect("stale target binding should remain structurally valid")
                .allow_queries(),
            )
            .expect("stale target should bind once");
        assert!(matches!(
            read_capability_plan_with(
                &fixture,
                mixed_read_definitions(&fixture),
                &static_read_policy(&fixture),
                &stale_target,
            ),
            Err(AiError::Forbidden)
        ));
    }
}

#[tokio::test]
async fn mixed_read_plan_rejects_registered_generated_mutations() {
    let automatic_fixture = automatic_mutation_fixture().await;
    let mutation_id = automatic_fixture
        .automatic_mutation_id
        .as_ref()
        .expect("automatic mutation should be registered");
    let definition = automatic_fixture
        .runtime
        .tool_catalog()
        .mutation_capability_model_definition(mutation_id, "create_record")
        .expect("mutation definition should project");
    assert!(matches!(
        read_capability_plan_with(
            &automatic_fixture,
            vec![definition],
            &AiToolPolicySet::new(ToolMaturity::ReadOnly),
            &automatic_fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));

    let read_fixture = fixture(Vec::new()).await;
    let mutation = read_fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
        .expect("static mutation should be registered");
    let definition = ModelToolDefinition {
        tool_id: mutation.id.as_str().to_owned(),
        provider_name: "records_update".to_owned(),
        fingerprint: mutation.fingerprint.clone(),
        description: mutation.description.clone(),
        parameters: mutation.argument_schema.clone(),
        strict: true,
        defer_loading: false,
    };
    let mut static_policy = AiToolPolicySet::new(ToolMaturity::SupervisedWrite);
    static_policy.bind(AiToolPolicyBinding {
        tool_id: mutation.id.clone(),
        fingerprint: mutation.fingerprint.clone(),
        enabled: true,
    });
    assert!(matches!(
        read_capability_plan_with(
            &read_fixture,
            vec![definition],
            &static_policy,
            &read_fixture.generated_target_policy,
        ),
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn mixed_read_plan_rejects_registered_subscriptions_and_duplicate_ids() {
    let fixture = fixture(Vec::new()).await;
    let subscription_catalog = generated_subscription_catalog();
    let subscription = subscription_catalog
        .capabilities()
        .next()
        .expect("one subscription capability should compile");
    let mut subscription_tools = AiToolCatalog::new();
    subscription_tools
        .register_subscription_capability_catalog(&subscription_catalog)
        .expect("subscription capability should register");
    let definition = subscription_tools
        .subscription_capability_model_definition(subscription.id(), "record_changed")
        .expect("subscription definition should project");
    let mut base = plan(&fixture);
    base.request.tools = vec![definition];
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    assert!(matches!(
        AiProviderCallPlan::new_with_read_capabilities(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            &subscription_tools,
            &AiToolPolicySet::new(ToolMaturity::ReadOnly),
            &AiGeneratedGraphqlTargetPolicySet::new(),
        ),
        Err(AiError::Forbidden)
    ));

    let (_, query_catalog) = generated_query_catalog();
    let generated_id = query_catalog
        .capabilities()
        .next()
        .expect("one query capability should compile")
        .id()
        .clone();
    let source_id = AiToolId::parse("records.read").expect("static tool ID should parse");
    let source = fixture
        .runtime
        .tool_catalog()
        .descriptor(&source_id)
        .expect("static descriptor should exist");
    let disclosure = fixture
        .runtime
        .tool_catalog()
        .disclosure_schema(&source_id)
        .expect("static disclosure should exist")
        .clone();
    let colliding = AiToolDescriptor::new(
        generated_id.as_str(),
        source.description.clone(),
        AiToolOperationKind::Query,
        source.document.clone(),
        source.argument_schema.clone(),
    )
    .expect("colliding static descriptor should validate")
    .with_result_projection(source.result_projection.clone())
    .with_graphql_contract(
        source
            .graphql_contract
            .clone()
            .expect("static descriptor should bind GraphQL"),
    );
    let mut colliding_catalog = AiToolCatalog::new();
    colliding_catalog
        .register_with_disclosure(STATIC_TOOL_SDL, colliding, disclosure)
        .expect("first colliding kind should register");
    assert!(matches!(
        colliding_catalog.register_query_capability_catalog(&query_catalog),
        Err(AiError::AlreadyExists(id)) if id == generated_id.as_str()
    ));
}

#[tokio::test]
async fn current_resolver_revocation_affects_next_static_and_generated_read() {
    let fixture = fixture(Vec::new()).await;
    let static_id = AiToolId::parse("records.read").expect("tool ID should parse");
    let generated_id = fixture
        .generated_query_id
        .as_ref()
        .expect("generated query should be registered");
    let generated_fingerprint = fixture
        .generated_query_fingerprint
        .as_deref()
        .expect("generated query fingerprint should be retained");

    fixture
        .runtime
        .execute_tool(
            fixture.lease.principal_reference(),
            &static_id,
            static_read_request(&fixture, "static-before-revocation"),
        )
        .await
        .expect("static resolver should initially authorize");
    fixture
        .runtime
        .execute_query_capability(
            fixture.lease.principal_reference(),
            generated_id,
            generated_fingerprint,
            generated_read_plan(),
            generated_read_invocation(&fixture, "generated-before-revocation"),
        )
        .await
        .expect("generated resolver should initially authorize");

    let resolutions_before = fixture.principal_resolutions.load(Ordering::SeqCst);
    fixture.fail_execution.store(true, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .runtime
            .execute_tool(
                fixture.lease.principal_reference(),
                &static_id,
                static_read_request(&fixture, "static-after-revocation"),
            )
            .await,
        Err(AiError::ToolExecutionFailed)
    ));
    assert!(matches!(
        fixture
            .runtime
            .execute_query_capability(
                fixture.lease.principal_reference(),
                generated_id,
                generated_fingerprint,
                generated_read_plan(),
                generated_read_invocation(&fixture, "generated-after-revocation"),
            )
            .await,
        Err(AiError::ToolExecutionFailed)
    ));
    assert!(
        fixture.principal_resolutions.load(Ordering::SeqCst) >= resolutions_before + 2,
        "each denied invocation must still resolve current authority"
    );
}

#[test]
fn ordinary_provider_plan_still_rejects_custom_tools() {
    let request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec![],
        input: vec![],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "fingerprint".to_owned(),
            description: "Read records".to_owned(),
            parameters: json!({"type": "object"}),
            strict: true,
            defer_loading: false,
        }],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let scope = AiScope::new("test", "test");
    let budget = AiBudgetReservationRequest {
        scope: scope.clone(),
        session_id,
        run_id,
        attempt_id: Uuid::new_v4(),
        lease_generation: 1,
        provider_kind: ProviderKind::OpenAiCompatible,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test".to_owned(),
        estimate: AiBudgetAmounts {
            runs: 1,
            ..Default::default()
        },
        idempotency_key: "test".to_owned(),
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(1),
    };
    let manifest = AiEgressManifest {
        provider_profile_id: "test".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope,
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: vec![],
        estimated_bytes: 0,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    assert!(matches!(
        AiProviderCallPlan::new(
            ProviderKind::OpenAiCompatible,
            request,
            budget,
            vec![manifest],
            "test"
        ),
        Err(AiError::InvalidInput(_))
    ));
}
