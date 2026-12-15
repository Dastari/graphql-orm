//! Call-plan and read-invocation builders for the provider-call tests.

use super::*;

pub(super) fn plan(fixture: &Fixture) -> AiProviderCallPlan {
    let request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec!["Return a bounded test response".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let budget = AiBudgetReservationRequest {
        scope: fixture.scope.clone(),
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        lease_generation: fixture.lease.lease_generation(),
        provider_kind: ProviderKind::OpenAiCompatible,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test-pricing-v1".to_owned(),
        estimate: AiBudgetAmounts {
            input_tokens: 100,
            output_tokens: 100,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 100,
            runs: 1,
        },
        idempotency_key: format!("provider:{}:1", fixture.lease.attempt_id()),
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(2),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let manifest = AiEgressManifest {
        provider_profile_id: "mock-profile".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local-mock".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: fixture.scope.clone(),
        session_id: Some(fixture.lease.session_id()),
        run_id: Some(fixture.lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "message_block".to_owned(),
            reference: "test-source".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes,
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test_inference".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    };
    AiProviderCallPlan::new(
        ProviderKind::OpenAiCompatible,
        request,
        budget,
        vec![manifest],
        "provider-call-test",
    )
    .expect("test provider plan should validate")
}

pub(super) fn web_search_plan(
    fixture: &Fixture,
    maximum_builtin_tool_calls: u64,
) -> AiProviderCallPlan {
    let mut base = plan(fixture);
    base.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: crate::ModelWebSearchDomainPolicy::AllowedDomains {
            domains: vec!["example.com".to_owned()],
        },
    }];
    base.request.maximum_builtin_tool_calls = Some(maximum_builtin_tool_calls);
    base.budget.estimate.tool_units = maximum_builtin_tool_calls;
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let mut web_search_manifest = base.transfers[0].clone();
    web_search_manifest.capability = AiEgressCapability::WebSearch;
    base.transfers.push(web_search_manifest);
    AiProviderCallPlan::new(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
    )
    .expect("web-search provider plan should validate")
}

pub(super) fn tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("tool should be registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let mut base = plan(fixture);
    base.request.tools = vec![ModelToolDefinition {
        tool_id: descriptor.id.as_str().to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: descriptor.fingerprint.clone(),
        description: descriptor.description.clone(),
        parameters: descriptor.argument_schema.clone(),
        strict: true,
        defer_loading: false,
    }];
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    AiProviderCallPlan::new_with_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("registered enabled read-only tool plan should validate")
}

pub(super) fn dynamic_web_search_plan(
    fixture: &Fixture,
    maximum_builtin_tool_calls: u64,
) -> AiProviderCallPlan {
    let mut base = tool_plan(fixture);
    base.request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: crate::ModelWebSearchDomainPolicy::AllowedDomains {
            domains: vec!["example.com".to_owned()],
        },
    }];
    base.request.maximum_builtin_tool_calls = Some(maximum_builtin_tool_calls);
    base.budget.estimate.tool_units = maximum_builtin_tool_calls;
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let mut web_search_manifest = base.transfers[0].clone();
    web_search_manifest.capability = AiEgressCapability::WebSearch;
    base.transfers.push(web_search_manifest);
    AiProviderCallPlan::new_with_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &static_read_policy(fixture),
    )
    .expect("dynamic-tool and web-search provider plan should validate")
}

pub(super) fn static_read_policy(fixture: &Fixture) -> AiToolPolicySet {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("static read tool should be registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    policy
}

pub(super) fn mixed_read_definitions(fixture: &Fixture) -> Vec<ModelToolDefinition> {
    let static_id = AiToolId::parse("records.read").expect("tool ID should parse");
    let generated_id = fixture
        .generated_query_id
        .as_ref()
        .expect("mixed fixture should expose its generated query");
    vec![
        fixture
            .runtime
            .tool_catalog()
            .read_only_model_definition(&static_id, "records_read")
            .expect("static read definition should project"),
        fixture
            .runtime
            .tool_catalog()
            .query_capability_model_definition(generated_id, "generated_record")
            .expect("generated query definition should project"),
    ]
}

pub(super) fn mixed_read_plan(fixture: &Fixture) -> AiProviderCallPlan {
    read_capability_plan_with(
        fixture,
        mixed_read_definitions(fixture),
        &static_read_policy(fixture),
        &fixture.generated_target_policy,
    )
    .expect("mixed read capability plan should validate")
}

pub(super) fn read_rule_binding_snapshot(
    plan: &AiProviderCallPlan,
) -> Vec<(String, ToolMaturity, AiApprovalRule)> {
    plan.tool_rule_bindings
        .iter()
        .map(|binding| {
            (
                binding.fingerprint.clone(),
                binding.maturity,
                binding.approval,
            )
        })
        .collect()
}

pub(super) fn read_capability_plan_with(
    fixture: &Fixture,
    definitions: Vec<ModelToolDefinition>,
    static_policy: &AiToolPolicySet,
    generated_targets: &AiGeneratedGraphqlTargetPolicySet,
) -> Result<AiProviderCallPlan, AiError> {
    let mut base = plan(fixture);
    base.request.tools = definitions;
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    AiProviderCallPlan::new_with_read_capabilities(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        static_policy,
        generated_targets,
    )
}

pub(super) fn static_read_request(fixture: &Fixture, correlation_id: &str) -> ToolGraphqlRequest {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("static read tool should be registered");
    let contract = descriptor
        .graphql_contract
        .clone()
        .expect("static read tool should bind GraphQL");
    ToolGraphqlRequest {
        document: descriptor.document.clone(),
        operation_name: contract.operation_name.clone(),
        contract,
        variables: json!({"recordId": correlation_id}),
        invocation: GraphqlInvocationContext {
            run_id: fixture.lease.run_id(),
            tool_call_id: AiToolCallId::new(),
            scope: fixture.scope.clone(),
            correlation_id: correlation_id.to_owned(),
            causation_id: correlation_id.to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        },
    }
}

pub(super) fn generated_read_plan() -> serde_json::Value {
    json!({
        "arguments": {"recordId": "generated-1"},
        "fields": {"recordId": true, "subject": true},
        "relationships": {}
    })
}

pub(super) fn generated_read_invocation(
    fixture: &Fixture,
    correlation_id: &str,
) -> GraphqlInvocationContext {
    GraphqlInvocationContext {
        run_id: fixture.lease.run_id(),
        tool_call_id: AiToolCallId::new(),
        scope: fixture.scope.clone(),
        correlation_id: correlation_id.to_owned(),
        causation_id: correlation_id.to_owned(),
        delegation_reference: None,
        idempotency_key: None,
    }
}

pub(super) fn stateless_tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let mut plan = tool_plan(fixture);
    plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
    plan.transfers[0].estimated_bytes = plan.request.conservative_egress_bytes();
    plan
}

pub(super) fn attachment_plan(fixture: &Fixture, bytes: &[u8]) -> AiProviderCallPlan {
    let mut base = plan(fixture);
    let attachment = ModelInputBlock::Attachment {
        attachment_id: Uuid::new_v4().to_string(),
        mime: "image/png".to_owned(),
        byte_count: bytes.len() as u64,
        sha256: hex::encode(sha2::Sha256::digest(bytes)),
    };
    let exact_reference = attachment
        .attachment_egress_reference()
        .expect("attachment source should be canonical");
    base.request.input.push(attachment);
    base.budget.estimate.image_units = 1;
    let estimated_bytes = base.request.conservative_egress_bytes();
    base.transfers[0].attachment_count = 1;
    base.transfers[0].estimated_bytes = estimated_bytes;
    let image_manifest = AiEgressManifest {
        provider_profile_id: "mock-profile".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: base.request.model.clone(),
        destination: "local-mock".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ImageAnalysis,
        scope: fixture.scope.clone(),
        session_id: Some(fixture.lease.session_id()),
        run_id: Some(fixture.lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "attachment".to_owned(),
            reference: exact_reference,
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes,
        estimated_tokens: 100,
        attachment_count: 1,
        purpose: "test_image_analysis".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    };
    base.transfers.push(image_manifest);
    AiProviderCallPlan::new(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
    )
    .expect("exact attachment provider plan should validate")
}

pub(super) fn supervised_tool_plan(fixture: &Fixture) -> AiProviderCallPlan {
    supervised_tool_plan_with(fixture, |_| {})
}

/// Builds the supervised tool plan after `adjust` changes its request.
pub(super) fn supervised_tool_plan_with(
    fixture: &Fixture,
    adjust: impl FnOnce(&mut crate::ModelRequest),
) -> AiProviderCallPlan {
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
        .expect("supervised tool should be registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::SupervisedWrite);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let mut base = plan(fixture);
    base.request.tools = vec![ModelToolDefinition {
        tool_id: descriptor.id.as_str().to_owned(),
        provider_name: "records_update".to_owned(),
        fingerprint: descriptor.fingerprint.clone(),
        description: descriptor.description.clone(),
        parameters: descriptor.argument_schema.clone(),
        strict: true,
        defer_loading: false,
    }];
    adjust(&mut base.request);
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    AiProviderCallPlan::new_with_supervised_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("registered enabled supervised tool plan should validate")
}
