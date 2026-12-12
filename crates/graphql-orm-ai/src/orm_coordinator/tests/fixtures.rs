//! Shared principals, rules, plans, checkpoints, and coordinators.

use super::*;

pub(super) fn principal_reference() -> PrincipalReference {
    AuthPrincipal::from(
        AuthUser::new("coordinator-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("coordinator-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
    .reference()
}

pub(super) fn test_scope() -> AiScope {
    AiScope::new("test", "coordinator-scope").with_tenant_id("coordinator-tenant")
}

pub(super) fn test_rules(scope: AiScope) -> AiResolvedRuleSet {
    test_rules_with_fingerprint(scope, '1')
}

fn test_rules_with_fingerprint(scope: AiScope, fingerprint: char) -> AiResolvedRuleSet {
    let applied_layers = vec![crate::AiAppliedRuleLayer {
        scope: scope.clone(),
        row_version: i64::from(
            fingerprint
                .to_digit(16)
                .expect("test fingerprint marker should be hexadecimal"),
        ),
    }];
    AiResolvedRuleSet::new(
        scope,
        crate::AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Restricted,
            maximum_tool_maturity: crate::ToolMaturity::ReadOnly,
            approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: true,
            budget: crate::AiRuleBudgetCeilings {
                maximum_steps: Some(16),
                maximum_duration_seconds: Some(3_600),
                maximum_output_tokens: Some(16_000),
                maximum_cost_microunits: Some(10_000_000),
                maximum_provider_calls: Some(8),
                maximum_tool_units: Some(100),
                maximum_web_search_calls: Some(4),
                maximum_image_units: Some(100),
            },
        },
        applied_layers,
    )
    .expect("test rules should validate")
}

pub(super) struct TestRuleResolver;

#[async_trait]
impl AiAgentRuleResolver for TestRuleResolver {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        AiAgentRuleResolution::new(test_rules(scope.clone()), time::OffsetDateTime::now_utc())
    }
}

pub(super) struct ChangingRuleResolver(pub(super) AtomicUsize);

#[async_trait]
impl AiAgentRuleResolver for ChangingRuleResolver {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        let call = self.0.fetch_add(1, Ordering::SeqCst);
        AiAgentRuleResolution::new(
            test_rules_with_fingerprint(scope.clone(), if call == 0 { '1' } else { '4' }),
            time::OffsetDateTime::now_utc(),
        )
    }
}

pub(super) fn test_route() -> AiToolResultEgressRoute {
    AiToolResultEgressRoute::new(
        "test-provider-profile",
        "test-provider-boundary",
        AiDestinationTrust::ExternalProcessor,
        "agent-test",
        "none",
        "egress-v1",
    )
    .expect("test route should validate")
}

pub(super) fn retained_descriptor() -> crate::AiProviderSessionDescriptor {
    crate::AiProviderSessionDescriptor::new(
        crate::ProviderKind::OpenAi,
        "coordinator-test-profile",
        "coordinator-test-model",
        "a".repeat(64),
        "test-provider-retained/v1",
        "b".repeat(64),
    )
    .expect("retained test descriptor should validate")
}

pub(super) fn retained_claim(
    lease: &AiRunLease,
    descriptor: crate::AiProviderSessionDescriptor,
) -> crate::AiProviderSessionClaim {
    crate::AiProviderSessionClaim {
        binding_id: Uuid::new_v4(),
        session_id: lease.session_id(),
        run_id: lease.run_id(),
        attempt_id: lease.attempt_id(),
        run_lease_generation: lease.lease_generation(),
        binding_claim_generation: 1,
        binding_row_version: 1,
        claim_expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
        through_message_sequence: 0,
        transcript_fingerprint: "c".repeat(64),
        principal_reference: lease.principal_reference().clone(),
        descriptor,
    }
}

pub(super) fn test_manifest(
    lease: &AiRunLease,
    capability: AiEgressCapability,
) -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "test-provider-profile".to_owned(),
        provider_kind: "openai".to_owned(),
        model: "coordinator-test-model".to_owned(),
        destination: "test-provider-boundary".to_owned(),
        destination_trust: AiDestinationTrust::ExternalProcessor,
        capability,
        scope: test_scope(),
        session_id: Some(lease.session_id()),
        run_id: Some(lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "test".to_owned(),
            reference: "test-result".to_owned(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::ResolverResult,
        }],
        estimated_bytes: 64,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "agent-test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    }
}

#[cfg(feature = "provider-codex-app-server")]
pub(super) fn canonical_dynamic_plan(
    lease: &AiRunLease,
) -> (AiProviderCallPlan, crate::ModelToolDefinition) {
    let (catalog, definition) = crate::providers::canonical_dynamic_tool_catalog();
    let tool_id = crate::AiToolId::parse(definition.tool_id.clone())
        .expect("canonical generated tool ID should validate");
    let descriptor = catalog
        .descriptor(&tool_id)
        .expect("canonical generated descriptor should be registered");
    let mut policy = crate::AiToolPolicySet::new(crate::ToolMaturity::ReadOnly);
    policy.bind(crate::AiToolPolicyBinding {
        tool_id,
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let scope = test_scope();
    let request = crate::ModelRequest {
        model: "model-1".to_owned(),
        instructions: Vec::new(),
        input: vec![crate::ModelInputBlock::Text {
            text: "Use inventory_count with Limit 3 and return the count.".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![definition.clone()],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    };
    let budget = crate::AiBudgetReservationRequest {
        scope: scope.clone(),
        session_id: lease.session_id(),
        run_id: lease.run_id(),
        attempt_id: lease.attempt_id(),
        lease_generation: lease.lease_generation(),
        provider_kind: crate::ProviderKind::LocalHarness,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "canonical-codex-v1".to_owned(),
        estimate: crate::AiBudgetAmounts {
            output_tokens: 128,
            runs: 1,
            tool_units: 1,
            ..crate::AiBudgetAmounts::default()
        },
        idempotency_key: Uuid::new_v4().to_string(),
        expires_at: time::OffsetDateTime::now_utc() + Duration::minutes(5),
    };
    let manifest = AiEgressManifest {
        provider_profile_id: "canonical-codex-profile".to_owned(),
        provider_kind: crate::ProviderKind::LocalHarness.as_str().to_owned(),
        model: request.model.clone(),
        destination: "sandboxed-local-harness".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope,
        session_id: Some(lease.session_id()),
        run_id: Some(lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "user_message".to_owned(),
            reference: "canonical-generated-tool-test".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 64,
        attachment_count: 0,
        purpose: "answer-with-registered-tool".to_owned(),
        retention: "provider-session".to_owned(),
        residency: None,
        policy_version: "canonical-egress-v1".to_owned(),
        consent_reference: None,
    };
    let plan = AiProviderCallPlan::new_with_tools(
        crate::ProviderKind::LocalHarness,
        request,
        budget,
        vec![manifest],
        "canonical-generated-dynamic-turn",
        &catalog,
        &policy,
    )
    .expect("canonical generated dynamic plan should validate");
    (plan, definition)
}

pub(super) fn adopted_read_only_checkpoint(
    lease: &AiRunLease,
    checkpoint_id: Uuid,
) -> AiAdoptedReadOnlyToolBatch {
    let result = AiProviderCallResult::test_result(
        lease,
        None,
        "adopted-response",
        vec![("adopted-call", "test.read", json!({}))],
    );
    let persisted = AiPersistedApplicationToolCall::test_completed(
        lease.clone(),
        "adopted-call",
        "test.read",
        Some(json!({"record": "safe"})),
        Some(test_manifest(lease, AiEgressCapability::ToolResult)),
    );
    let continuation = AiAgentContinuation::from_persisted_results(
        ModelContinuation::ProviderResponse {
            response_id: "adopted-response".to_owned(),
        },
        crate::ModelReasoningEffort::Unspecified,
        &[persisted],
        Vec::new(),
    )
    .expect("test continuation should bind");
    let resolution =
        AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    let rule_usage = AiRuleRunUsage::default()
        .accept_provider_with_web_searches(result.usage(), 0, &resolution)
        .and_then(|usage| usage.accept_tool_calls(1, &resolution))
        .expect("adopted usage should fit test rules");
    AiAdoptedReadOnlyToolBatch::new(
        checkpoint_id,
        1,
        1,
        test_scope(),
        continuation,
        resolution.rules().fingerprint().to_owned(),
        rule_usage,
    )
}

pub(super) fn limits(heartbeat_millis: i64) -> AiReadOnlyAgentCoordinatorLimits {
    limits_with_provider_turns(heartbeat_millis, 4)
}

pub(super) fn limits_with_provider_turns(
    heartbeat_millis: i64,
    maximum_provider_turns: u32,
) -> AiReadOnlyAgentCoordinatorLimits {
    AiReadOnlyAgentCoordinatorLimits::new(
        AiAgentLoopLimits::new(maximum_provider_turns, 8)
            .expect("test loop limits should validate"),
        Duration::milliseconds(heartbeat_millis),
    )
    .expect("test coordinator limits should validate")
}

pub(super) fn coordinator(
    run: Arc<TestRunControl>,
    provider: Arc<TestProviderExecutor>,
    planner: Arc<TestPlanner>,
    expose_tool_result: bool,
    coordinator_limits: AiReadOnlyAgentCoordinatorLimits,
) -> AiReadOnlyAgentCoordinator {
    AiReadOnlyAgentCoordinator::new(
        run,
        provider,
        Arc::new(TestToolExecutor {
            expose_result: expose_tool_result,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        coordinator_limits,
    )
}
