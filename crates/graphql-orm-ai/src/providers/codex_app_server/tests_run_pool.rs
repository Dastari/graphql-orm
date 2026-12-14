//! Run pool thread and turn binding tests.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use agql_auth::FixedClock;
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use uuid::Uuid;

use super::tests::{
    Counters, FakeDynamicResponder, binding, binding_for_owner, bootstrap_instructions,
    canonical_dynamic_tool_catalog, capability_session_binding, dynamic_model_request,
    dynamic_registration, dynamic_tool, generated_relational_query_surface, model_request,
    opened_session_with_descriptor, opened_session_with_effort, pool,
    principal_reference_for_owner, provider_context, reasoning_registration, registration, turn,
    turn_with_effort,
};
use super::{AiCodexAppServerProvider, AiCodexAppServerRegistration, AiCodexAppServerTurnInput};
use crate::{
    AiProvider, AiProviderCapabilitySessionBinding, AiProviderRunBinding,
    AiProviderRunCloseOutcome, AiProviderRunCloseReason, AiProviderSessionDeletionService, AiScope,
    AiSessionId, ModelContinuationMode, ModelReasoningEffort, ModelRequest, ModelToolDefinition,
    ProviderDynamicToolCall, ProviderDynamicToolResponder, ProviderDynamicToolResult,
    ProviderError, ProviderKind,
};

fn opened_session(
    binding: AiProviderRunBinding,
    registration: &AiCodexAppServerRegistration,
    cursor: crate::AiProviderSessionCursor,
) -> crate::AiOpenedProviderSession {
    opened_session_with_effort(
        binding,
        registration,
        cursor,
        ModelReasoningEffort::Unspecified,
    )
}

fn capability_registration(
    effort: ModelReasoningEffort,
) -> (
    Arc<AiCodexAppServerRegistration>,
    AiProviderCapabilitySessionBinding,
) {
    let base = dynamic_registration("1.0.0");
    let binding = capability_session_binding(&base, effort);
    let registration = Arc::new(
        (*base)
            .clone()
            .with_capability_session_binding(binding.clone())
            .expect("exact capability-session binding should be admitted"),
    );
    (registration, binding)
}

fn mixed_read_surface() -> (
    crate::AiToolCatalog,
    ModelToolDefinition,
    ModelToolDefinition,
    Value,
    ModelRequest,
) {
    let (mut catalog, static_definition) = canonical_dynamic_tool_catalog();
    let (compiled, _, generated_definition, generated_plan) = generated_relational_query_surface();
    catalog
        .register_query_capability_catalog(&compiled)
        .expect("generated query catalogue should join the static catalogue");
    let request = ModelRequest {
        instructions: Vec::new(),
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: vec![static_definition.clone(), generated_definition.clone()],
        ..model_request()
    };
    (
        catalog,
        static_definition,
        generated_definition,
        generated_plan,
        request,
    )
}

fn mixed_registration() -> Arc<AiCodexAppServerRegistration> {
    Arc::new(
        (*dynamic_registration("1.0.0"))
            .clone()
            .with_bootstrap_instructions(bootstrap_instructions()),
    )
}

struct MixedDynamicResponder {
    generated: ModelToolDefinition,
    plan: Value,
}

#[async_trait]
impl ProviderDynamicToolResponder for MixedDynamicResponder {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        if call.tool_id() == self.generated.tool_id
            && call.tool_fingerprint() == self.generated.fingerprint
            && call.arguments() == &self.plan
        {
            return ProviderDynamicToolResult::new(&call, json!({"ok": true}));
        }
        let expected = dynamic_tool();
        if call.tool_id() == expected.tool_id
            && call.tool_fingerprint() == expected.fingerprint
            && call.arguments() == &json!({"Limit": 3})
        {
            return ProviderDynamicToolResult::new(&call, json!({"count": 3}));
        }
        Err(ProviderError::Rejected)
    }
}

#[tokio::test]
async fn one_exact_binding_reuses_one_process_across_fresh_turns() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 2, 4);
    let binding = binding();
    for _ in 0..2 {
        let events = pool
            .start_fresh_turn(binding, registration("1.0.0"), turn())
            .await
            .expect("turn should start")
            .collect::<Vec<_>>()
            .await;
        assert_eq!(events.len(), 4);
    }
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn detached_cleanup_uses_a_fresh_process_for_fail_closed_absence_confirmation() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-test")
            .expect("retained cursor should validate");
    let counters = Arc::new(Counters::new());
    counters.delete_fails.store(true, Ordering::SeqCst);
    let deletion_pool = pool(counters.clone(), 2, 4);

    deletion_pool
        .delete_or_confirm_detached_thread_absent(registration("1.0.0"), &cursor)
        .await
        .expect("authoritative absence should complete cleanup");
    assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
    assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);

    let present_counters = Arc::new(Counters::new());
    present_counters.delete_fails.store(true, Ordering::SeqCst);
    present_counters
        .absence_confirmed
        .store(false, Ordering::SeqCst);
    let present_pool = pool(present_counters.clone(), 2, 4);
    assert!(matches!(
        present_pool
            .delete_or_confirm_detached_thread_absent(registration("1.0.0"), &cursor)
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(present_counters.launches.load(Ordering::SeqCst), 2);
    assert_eq!(
        present_counters
            .absence_confirmations
            .load(Ordering::SeqCst),
        1
    );
}

#[tokio::test]
async fn detached_cleanup_requires_absence_even_after_delete_acknowledgement() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-test")
            .unwrap();
    let counters = Arc::new(Counters::new());
    counters.absence_confirmed.store(false, Ordering::SeqCst);
    let deletion_pool = pool(counters.clone(), 2, 4);
    assert!(
        deletion_pool
            .delete_or_confirm_detached_thread_absent(registration("1.0.0"), &cursor,)
            .await
            .is_err()
    );
    assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 2);
}

fn cleanup_request(
    descriptor: crate::AiProviderSessionDescriptor,
    cursor: crate::AiProviderSessionCursor,
) -> crate::AiProviderSessionDeletionRequest {
    let now = time::OffsetDateTime::now_utc();
    crate::AiProviderSessionDeletionRequest::new(
        crate::AiProviderSessionCleanupClaim {
            binding_id: Uuid::new_v4(),
            session_id: AiSessionId(Uuid::new_v4()),
            scope: AiScope::new("project", "cleanup-test"),
            descriptor,
            cleanup_worker_id: "cleanup-worker".to_owned(),
            cleanup_generation: 1,
            cleanup_expires_at: now + time::Duration::minutes(1),
            row_version: 1,
        },
        cursor,
    )
}

#[tokio::test]
async fn detached_cleanup_uses_stable_profile_and_cursor_namespace() {
    let registration = registration("2.0.0");
    let counters = Arc::new(Counters::new());
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 2, 4));
    let now = time::OffsetDateTime::now_utc();
    let deletion = provider.provider_session_deletion_service(Arc::new(FixedClock::new(now)));
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-test")
            .expect("retired cursor should validate");
    let retired = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        "retired-model",
        "f".repeat(64),
        "retired-app-server-protocol",
        "e".repeat(64),
    )
    .expect("retired descriptor should validate");

    deletion
        .delete_or_confirm_absent(&cleanup_request(retired, cursor.clone()))
        .await
        .expect("the stable provider-state namespace should admit cleanup");
    assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
    assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);

    for rejected in [
        crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            "another-profile",
            registration.logical_model(),
            "a".repeat(64),
            registration.protocol_version(),
            "e".repeat(64),
        )
        .expect("cross-profile descriptor should validate"),
        crate::AiProviderSessionDescriptor::new(
            ProviderKind::OpenAi,
            registration.provider_profile_id(),
            registration.logical_model(),
            "a".repeat(64),
            registration.protocol_version(),
            "e".repeat(64),
        )
        .expect("cross-provider descriptor should validate"),
    ] {
        assert!(matches!(
            deletion
                .delete_or_confirm_absent(&cleanup_request(rejected, cursor.clone()))
                .await,
            Err(ProviderError::Rejected)
        ));
    }
    let wrong_cursor =
        crate::AiProviderSessionCursor::new("another.thread.kind", "thread-retained-test")
            .expect("cross-kind cursor should validate");
    let current = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
            .expect("current fingerprint should validate"),
        registration.protocol_version(),
        "e".repeat(64),
    )
    .expect("current descriptor should validate");
    assert!(matches!(
        deletion
            .delete_or_confirm_absent(&cleanup_request(current, wrong_cursor))
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn empty_retained_thread_binds_exact_dynamic_definitions_before_content() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let cursor = pool
        .create_empty_thread(
            binding,
            dynamic_registration("1.0.0"),
            ModelReasoningEffort::Unspecified,
            vec![dynamic_tool()],
            None,
        )
        .await
        .expect("empty retained thread should create");
    assert_eq!(cursor.kind(), "codex.app_server.thread.v2");
    assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.created_dynamic_tools.load(Ordering::SeqCst), 1);
    pool.discard_empty_thread(binding, &cursor)
        .await
        .expect("failed durable bind should delete exact empty thread");
    assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);

    assert!(matches!(
        pool.create_empty_thread(
            binding,
            registration("1.0.0"),
            ModelReasoningEffort::Unspecified,
            vec![dynamic_tool()],
            None,
        )
        .await,
        Err(ProviderError::Unsupported)
    ));
}

#[tokio::test]
async fn newly_bound_dynamic_turn_uses_creating_process_without_resume() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let registration = dynamic_registration("1.0.0");
    let cursor = pool
        .create_empty_thread(
            binding,
            registration.clone(),
            ModelReasoningEffort::Unspecified,
            vec![dynamic_tool()],
            None,
        )
        .await
        .expect("retained dynamic thread should create");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("executor activation should match the exact cursor and run");
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic request should convert");
    let events = pool
        .start_bound_dynamic_turn(
            binding,
            registration,
            opened,
            input,
            Arc::new(FakeDynamicResponder),
        )
        .await
        .expect("retained dynamic turn should start")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events.len(), 7);
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn provider_dispatches_executor_marked_session_to_initial_direct_turn() {
    let counters = Arc::new(Counters::new());
    let registration = dynamic_registration("1.0.0");
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 2));
    let request = dynamic_model_request();
    let context = provider_context(registration.provider_profile_id(), &request);
    let binding = context
        .run_binding()
        .expect("executor context should carry the exact run binding");
    let descriptor = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
            .expect("unspecified effort should be admitted"),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .expect("descriptor should validate");
    let cursor = provider
        .create_empty_session(&binding, &descriptor, &request)
        .await
        .expect("provider should create an empty thread");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("executor should mark only the exact new binding");
    let context = context
        .with_provider_session(opened)
        .expect("opened provider session should match the run context");
    let events = provider
        .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
        .await
        .expect("provider should dispatch initial activation directly")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events.len(), 7);
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn capability_bound_session_creates_resumes_and_discards_under_exact_admission() {
    let counters = Arc::new(Counters::new());
    let (registration, capability_binding) =
        capability_registration(ModelReasoningEffort::Unspecified);
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 2, 4));
    let request = dynamic_model_request();
    let context = provider_context(registration.provider_profile_id(), &request);
    let run_binding = context
        .run_binding()
        .expect("executor context should carry the exact run binding");
    let descriptor = crate::AiProviderSessionDescriptor::new_with_capability_binding(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.protocol_version(),
        "d".repeat(64),
        &capability_binding,
    )
    .expect("capability-bound descriptor should validate");

    let unadmitted = AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        pool(Arc::new(Counters::new()), 1, 2),
    );
    assert!(matches!(
        unadmitted
            .create_empty_session(&run_binding, &descriptor, &request)
            .await,
        Err(ProviderError::Rejected)
    ));

    let cursor = provider
        .create_empty_session(&run_binding, &descriptor, &request)
        .await
        .expect("admitted capability-bound session should create");
    let opened = opened_session_with_descriptor(run_binding, cursor.clone(), descriptor.clone())
        .activate_newly_bound_empty(run_binding, &cursor)
        .expect("newly bound cursor should activate");
    let first = provider
        .stream_with_dynamic_tools(
            request.clone().into(),
            context
                .clone()
                .with_provider_session(opened)
                .expect("opened session should match the request"),
            Arc::new(FakeDynamicResponder),
        )
        .await
        .expect("first capability-bound turn should start")
        .collect::<Vec<_>>()
        .await;
    assert!(first.iter().all(Result::is_ok));

    let resumed = opened_session_with_descriptor(run_binding, cursor, descriptor.clone());
    let continuation = provider
        .stream_with_dynamic_tools(
            request.clone().into(),
            context
                .with_provider_session(resumed)
                .expect("resumed session should match the request"),
            Arc::new(FakeDynamicResponder),
        )
        .await
        .expect("capability-bound retained turn should resume")
        .collect::<Vec<_>>()
        .await;
    assert!(continuation.iter().all(Result::is_ok));

    let cleanup_binding = binding_for_owner(2);
    let cleanup_cursor = provider
        .create_empty_session(&cleanup_binding, &descriptor, &request)
        .await
        .expect("second exact empty session should create");
    provider
        .discard_empty_session(&cleanup_binding, &descriptor, &cleanup_cursor)
        .await
        .expect("failed-bind cleanup should admit the capability fingerprint");
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mixed_read_capabilities_start_newly_bound_dynamic_turn_without_resume() {
    let counters = Arc::new(Counters::new());
    let registration = mixed_registration();
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
    let (_catalog, _static_definition, _generated_definition, _generated_plan, request) =
        mixed_read_surface();
    let context = provider_context(registration.provider_profile_id(), &request);
    let binding = context
        .run_binding()
        .expect("executor context should carry the exact run binding");
    let descriptor = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
            .expect("unspecified effort should be admitted"),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .expect("descriptor should validate");
    let cursor = provider
        .create_empty_session(&binding, &descriptor, &request)
        .await
        .expect("mixed definition set should create a persistent empty thread");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("newly bound empty activation should match the created cursor");
    let context = context
        .with_provider_session(opened)
        .expect("opened provider session should match the run context");
    counters.tool_free.store(true, Ordering::SeqCst);
    let events = provider
        .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
        .await
        .expect("newly bound mixed turn should start without resume");
    let events = events.collect::<Vec<_>>().await;
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.created_dynamic_tools.load(Ordering::SeqCst), 2);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mixed_read_plan_first_turn_accepts_exact_bootstrap_and_rebuilt_definitions() {
    let counters = Arc::new(Counters::new());
    let registration = mixed_registration();
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
    let (catalog, static_definition, generated_definition, _, create_request) =
        mixed_read_surface();
    let rebuilt_static = catalog
        .read_only_model_definition(
            &crate::AiToolId::parse(&static_definition.tool_id)
                .expect("static tool ID should parse"),
            static_definition.provider_name.clone(),
        )
        .expect("static catalog definition should rebuild identically");
    let rebuilt_generated = catalog
        .query_capability_model_definition(
            &crate::AiToolId::parse(&generated_definition.tool_id)
                .expect("generated tool ID should parse"),
            generated_definition.provider_name.clone(),
        )
        .expect("generated catalog definition should rebuild identically");
    let mut first_turn = create_request.clone();
    first_turn.instructions = vec![
        "Use the exact registered application tool when it is required to answer the request."
            .to_owned(),
    ];
    first_turn.tools = vec![rebuilt_static, rebuilt_generated];
    let context = provider_context(registration.provider_profile_id(), &first_turn);
    let binding = context
        .run_binding()
        .expect("executor context should carry the exact run binding");
    let descriptor = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
            .expect("unspecified effort should be admitted"),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .expect("descriptor should validate");
    crate::AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
        crate::AiProviderCallPlan::new_with_read_capabilities(
            ProviderKind::LocalHarness,
            first_turn.clone(),
            crate::AiBudgetReservationRequest {
                scope: crate::AiScope::new("project", "test"),
                session_id: binding.session_id(),
                run_id: binding.run_id(),
                attempt_id: binding.attempt_id(),
                lease_generation: binding.lease_generation(),
                provider_kind: ProviderKind::LocalHarness,
                model: first_turn.model.clone(),
                reasoning_effort: first_turn.reasoning_effort,
                pricing_policy_version: "test-pricing-v1".to_owned(),
                estimate: crate::AiBudgetAmounts {
                    input_tokens: 1_000,
                    output_tokens: 1_000,
                    tool_units: 0,
                    image_units: 0,
                    cost_microunits: 0,
                    runs: 1,
                },
                idempotency_key: "mixed-bootstrap-first-turn".to_owned(),
                expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
            },
            vec![crate::AiEgressManifest {
                provider_profile_id: registration.provider_profile_id().to_owned(),
                provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
                model: first_turn.model.clone(),
                destination: "local-codex".to_owned(),
                destination_trust: crate::AiDestinationTrust::Local,
                capability: crate::AiEgressCapability::ModelInference,
                scope: crate::AiScope::new("project", "test"),
                session_id: Some(binding.session_id()),
                run_id: Some(binding.run_id()),
                sources: vec![crate::AiDataSourceRef {
                    kind: "message".to_owned(),
                    reference: "synthetic".to_owned(),
                    classification: crate::DataClassification::Public,
                    trust: crate::AiSourceTrust::UserProvided,
                }],
                estimated_bytes: first_turn.conservative_egress_bytes(),
                estimated_tokens: 100,
                attachment_count: 0,
                purpose: "test".to_owned(),
                retention: "none".to_owned(),
                residency: None,
                policy_version: "test".to_owned(),
                consent_reference: None,
            }],
            "mixed-bootstrap-first-turn",
            &catalog,
            &{
                let mut static_policy = crate::AiToolPolicySet::new(crate::ToolMaturity::ReadOnly);
                static_policy.bind(crate::AiToolPolicyBinding {
                    tool_id: crate::AiToolId::parse(&static_definition.tool_id)
                        .expect("static tool ID should parse"),
                    fingerprint: static_definition.fingerprint.clone(),
                    enabled: true,
                });
                static_policy
            },
            &{
                let generated_capability = catalog
                    .query_capabilities()
                    .find(|capability| capability.id().as_str() == generated_definition.tool_id)
                    .expect("generated capability should be registered");
                let mut generated_targets = crate::AiGeneratedGraphqlTargetPolicySet::new();
                generated_targets
                    .bind(
                        crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                            generated_capability.target_id().clone(),
                            generated_capability.finished_schema_fingerprint(),
                            generated_capability.semantic_catalog_fingerprint(),
                        )
                        .expect("generated target binding should validate")
                        .allow_queries(),
                    )
                    .expect("generated target should bind");
                generated_targets
            },
        )
        .expect("mixed static and generated read plan should validate"),
        crate::AiToolResultEgressRoute::new(
            "canonical-codex-profile",
            "sandboxed-local-harness",
            crate::AiDestinationTrust::Local,
            "answer-with-registered-tool",
            "provider-session",
            "canonical-egress-v1",
        )
        .expect("mixed result route should validate"),
        crate::AiResolvedRuleSet::new(
            crate::AiScope::new("project", "test"),
            crate::AiRuleConstraints {
                enabled: true,
                maximum_classification: crate::DataClassification::Restricted,
                maximum_tool_maturity: crate::ToolMaturity::ReadOnly,
                approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
                allowed_tool_fingerprints: None,
                allowed_provider_kinds: None,
                allowed_provider_capabilities: None,
                allow_provider_retention: true,
                allow_byok: false,
                budget: crate::AiRuleBudgetCeilings {
                    maximum_steps: Some(32),
                    maximum_duration_seconds: Some(3_600),
                    maximum_output_tokens: Some(100_000),
                    maximum_cost_microunits: Some(100_000_000),
                    maximum_provider_calls: Some(16),
                    maximum_tool_units: Some(1_000),
                    maximum_web_search_calls: Some(4),
                    maximum_image_units: Some(1_000),
                },
            },
            Vec::new(),
        )
        .expect("mixed rule set should validate"),
        false,
    )
    .expect("mixed experimental dynamic-tool plan should validate")
    .with_provider_session(
        crate::AiProviderSessionTurnPlan::new(descriptor.clone(), "d".repeat(64))
            .expect("provider-session plan should validate"),
    )
    .expect("provider-session plan should match the mixed retained call");

    let cursor = provider
        .create_empty_session(&binding, &descriptor, &create_request)
        .await
        .expect("mixed definition set should create a persistent empty thread");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("newly bound empty activation should match the created cursor");
    counters.tool_free.store(true, Ordering::SeqCst);
    let events = provider
        .stream_with_dynamic_tools(
            first_turn.into(),
            context
                .with_provider_session(opened)
                .expect("opened provider session should match the run context"),
            Arc::new(FakeDynamicResponder),
        )
        .await
        .expect("exact bootstrap copy and rebuilt canonical definitions should start once");
    let events = events.collect::<Vec<_>>().await;
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(counters.created_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mixed_read_plan_creates_newly_bound_generated_call_and_resumes() {
    let counters = Arc::new(Counters::new());
    let registration = mixed_registration();
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
    let (catalog, static_definition, generated_definition, generated_plan, request) =
        mixed_read_surface();
    let context = provider_context(registration.provider_profile_id(), &request);
    let binding = context
        .run_binding()
        .expect("executor context should carry the exact run binding");
    let mut static_policy = crate::AiToolPolicySet::new(crate::ToolMaturity::ReadOnly);
    static_policy.bind(crate::AiToolPolicyBinding {
        tool_id: crate::AiToolId::parse(&static_definition.tool_id)
            .expect("static tool ID should parse"),
        fingerprint: static_definition.fingerprint.clone(),
        enabled: true,
    });
    let generated_capability = catalog
        .query_capabilities()
        .find(|capability| capability.id().as_str() == generated_definition.tool_id)
        .expect("generated capability should be registered");
    let mut generated_targets = crate::AiGeneratedGraphqlTargetPolicySet::new();
    generated_targets
        .bind(
            crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                generated_capability.target_id().clone(),
                generated_capability.finished_schema_fingerprint(),
                generated_capability.semantic_catalog_fingerprint(),
            )
            .expect("generated target binding should validate")
            .allow_queries(),
        )
        .expect("generated target should bind");
    let scope = crate::AiScope::new("project", "test");
    let budget = crate::AiBudgetReservationRequest {
        scope: scope.clone(),
        session_id: binding.session_id(),
        run_id: binding.run_id(),
        attempt_id: binding.attempt_id(),
        lease_generation: binding.lease_generation(),
        provider_kind: ProviderKind::LocalHarness,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test-pricing-v1".to_owned(),
        estimate: crate::AiBudgetAmounts {
            input_tokens: 1_000,
            output_tokens: 1_000,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 0,
            runs: 1,
        },
        idempotency_key: "mixed-read-plan".to_owned(),
        expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    };
    let manifest = crate::AiEgressManifest {
        provider_profile_id: registration.provider_profile_id().to_owned(),
        provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local-codex".to_owned(),
        destination_trust: crate::AiDestinationTrust::Local,
        capability: crate::AiEgressCapability::ModelInference,
        scope,
        session_id: Some(binding.session_id()),
        run_id: Some(binding.run_id()),
        sources: vec![crate::AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic".to_owned(),
            classification: crate::DataClassification::Public,
            trust: crate::AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    crate::AiProviderCallPlan::new_with_read_capabilities(
        ProviderKind::LocalHarness,
        request.clone(),
        budget,
        vec![manifest],
        "mixed-read-plan",
        &catalog,
        &static_policy,
        &generated_targets,
    )
    .expect("mixed static and generated read plan should validate");

    let descriptor = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
            .expect("unspecified effort should be admitted"),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .expect("descriptor should validate");
    let cursor = provider
        .create_empty_session(&binding, &descriptor, &request)
        .await
        .expect("mixed definition set should create a persistent empty thread");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("newly bound empty activation should match the created cursor");
    *counters
        .dynamic_arguments
        .lock()
        .expect("dynamic argument fixture should not be poisoned") = Some(generated_plan.clone());
    let context = context
        .with_provider_session(opened)
        .expect("opened provider session should match the run context");
    let responder = MixedDynamicResponder {
        generated: generated_definition.clone(),
        plan: generated_plan,
    };
    let events = provider
        .stream_with_dynamic_tools(request.clone().into(), context, Arc::new(responder))
        .await
        .expect("newly bound generated-query turn should start once");
    let events = events.collect::<Vec<_>>().await;
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);

    let resumed = opened_session(binding, &registration, cursor);
    let resume_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        request,
        registration.bootstrap_instructions(),
    )
    .expect("later turn should reuse the frozen mixed definitions");
    let events = provider
        .pool
        .start_retained_dynamic_turn(
            binding,
            registration,
            resumed,
            resume_input,
            Arc::new(FakeDynamicResponder),
        )
        .await
        .expect("later turn should resume the same frozen thread");
    let events = events.collect::<Vec<_>>().await;
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn newly_bound_turn_reports_content_free_activation_phase() {
    let counters = Arc::new(Counters::new());
    let registration = mixed_registration();
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let (_, _, _, _, request) = mixed_read_surface();
    let cursor = pool
        .create_empty_thread(
            binding,
            registration.clone(),
            request.reasoning_effort,
            request.tools.clone(),
            None,
        )
        .await
        .expect("mixed empty thread should create");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("activation should validate");
    let mut mismatched = request.clone();
    mismatched.model = "other-model".to_owned();
    let mismatched_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        mismatched,
        registration.bootstrap_instructions(),
    )
    .expect("structurally valid model swap should convert");
    assert!(matches!(
        pool.start_bound_dynamic_turn(
            binding,
            registration.clone(),
            opened.clone(),
            mismatched_input,
            Arc::new(FakeDynamicResponder),
        )
        .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::ModelMismatch
        ))
    ));

    let other_registration = dynamic_registration("2.0.0");
    let swapped_session = opened_session(binding, &other_registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("crate marker alone is not registration proof");
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        request.clone(),
        registration.bootstrap_instructions(),
    )
    .expect("exact mixed input should convert");
    assert!(matches!(
        pool.start_bound_dynamic_turn(
            binding,
            registration.clone(),
            swapped_session,
            input,
            Arc::new(FakeDynamicResponder),
        )
        .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::OpenedSessionMismatch
        ))
    ));

    let empty_bootstrap_input = AiCodexAppServerTurnInput::try_from_dynamic_request(request)
        .expect("empty-instruction dynamic input should convert");
    assert!(matches!(
        pool.start_bound_dynamic_turn(
            binding,
            registration,
            opened,
            empty_bootstrap_input,
            Arc::new(FakeDynamicResponder),
        )
        .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::BootstrapFingerprintMismatch
        ))
    ));
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
    let encoded = format!(
        "{}",
        crate::AiProviderBoundTurnRejection::FrozenDefinitionMismatch
    );
    assert_eq!(encoded, "provider_bound_turn_frozen_definition_mismatch");
    assert!(!encoded.contains("cursor"));
    assert!(!encoded.contains("prompt"));
}

#[tokio::test]
async fn provider_dispatches_tool_free_newly_bound_session_directly() {
    let counters = Arc::new(Counters::new());
    let registration = registration("1.0.0");
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 2));
    let mut request = model_request();
    request.continuation_mode = ModelContinuationMode::ProviderRetained;
    request.instructions.clear();
    let context = provider_context(registration.provider_profile_id(), &request);
    let binding = context
        .run_binding()
        .expect("executor context should carry the exact run binding");
    let descriptor = crate::AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        registration.provider_profile_id(),
        registration.logical_model(),
        registration
            .provider_session_fingerprint(ModelReasoningEffort::Unspecified)
            .expect("unspecified effort should be admitted"),
        registration.protocol_version(),
        "d".repeat(64),
    )
    .expect("descriptor should validate");
    let cursor = provider
        .create_empty_session(&binding, &descriptor, &request)
        .await
        .expect("provider should create a tool-free empty thread");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("executor should mark only the exact new binding");
    let context = context
        .with_provider_session(opened)
        .expect("opened provider session should match the run context");
    let events = provider
        .stream(request.into(), context)
        .await
        .expect("provider should dispatch tool-free activation directly")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events.len(), 4);
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn newly_bound_tool_free_activation_is_exact_and_one_shot() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 2, 3);
    let binding = binding();
    let registration = registration("1.0.0");
    let cursor = pool
        .create_empty_thread(
            binding,
            registration.clone(),
            ModelReasoningEffort::Unspecified,
            Vec::new(),
            None,
        )
        .await
        .expect("empty retained thread should create");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("executor activation should match");
    let replay = opened.clone();
    let events = pool
        .start_bound_turn(binding, registration.clone(), opened, turn())
        .await
        .expect("initial bound turn should start directly")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events.len(), 4);
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 0);
    assert!(matches!(
        pool.start_bound_turn(binding, registration, replay, turn())
            .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::ActivationUnavailable
        ))
    ));
}

#[tokio::test]
async fn newly_bound_activation_rejects_cursor_process_and_tool_swaps() {
    let counters = Arc::new(Counters::new());
    let primary_pool = pool(counters.clone(), 2, 3);
    let binding = binding();
    let registration = dynamic_registration("1.0.0");
    let created = primary_pool
        .create_empty_thread(
            binding,
            registration.clone(),
            ModelReasoningEffort::Unspecified,
            vec![dynamic_tool()],
            None,
        )
        .await
        .expect("empty retained thread should create");
    let other_binding = AiProviderRunBinding::new_for_principal_reference(
        binding.session_id(),
        binding.run_id(),
        binding.attempt_id(),
        binding.lease_generation(),
        &principal_reference_for_owner(2),
    )
    .expect("same fence with another owner should construct for rejection testing");
    assert!(matches!(
        opened_session(binding, &registration, created.clone())
            .activate_newly_bound_empty(other_binding, &created),
        Err(crate::AiError::Conflict)
    ));
    let swapped = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        "thread-retained-swapped",
    )
    .expect("swapped cursor should be structurally valid");
    let opened = opened_session(binding, &registration, swapped.clone())
        .activate_newly_bound_empty(binding, &swapped)
        .expect("crate marker alone is not the process correlation proof");
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic input should validate");
    assert!(matches!(
        primary_pool
            .start_bound_dynamic_turn(
                binding,
                registration.clone(),
                opened,
                input,
                Arc::new(FakeDynamicResponder),
            )
            .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::CursorFingerprintMismatch
        ))
    ));
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);

    let other_counters = Arc::new(Counters::new());
    let other_pool = pool(other_counters.clone(), 1, 2);
    let opened = opened_session(binding, &registration, created.clone())
        .activate_newly_bound_empty(binding, &created)
        .expect("exact activation should validate");
    assert!(matches!(
        other_pool
            .start_bound_dynamic_turn(
                binding,
                registration,
                opened,
                AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
                    .expect("dynamic input should validate"),
                Arc::new(FakeDynamicResponder),
            )
            .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::ProcessBindingMissing
        ))
    ));
    assert_eq!(other_counters.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn later_run_resumes_committed_cursor_on_a_new_process() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let later_binding = binding_for_owner(1);
    let registration = reasoning_registration("1.0.0", true);
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-test")
            .expect("committed cursor should validate");
    let opened = opened_session_with_effort(
        later_binding,
        &registration,
        cursor,
        ModelReasoningEffort::Max,
    );
    let mut request = dynamic_model_request();
    request.reasoning_effort = ModelReasoningEffort::Max;
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(request)
        .expect("dynamic input should validate");
    let events = pool
        .start_retained_dynamic_turn(
            later_binding,
            registration,
            opened,
            input,
            Arc::new(FakeDynamicResponder),
        )
        .await
        .expect("later retained claim should use resume path")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events.len(), 7);
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
    assert_eq!(counters.retained_turns.load(Ordering::SeqCst), 1);
    assert_eq!(
        counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .as_slice(),
        &[ModelReasoningEffort::Max]
    );
}

#[tokio::test]
async fn newly_bound_activation_rejects_changed_frozen_tool_definition() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let registration = dynamic_registration("1.0.0");
    let cursor = pool
        .create_empty_thread(
            binding,
            registration.clone(),
            ModelReasoningEffort::Unspecified,
            vec![dynamic_tool()],
            None,
        )
        .await
        .expect("empty dynamic thread should create");
    let opened = opened_session(binding, &registration, cursor.clone())
        .activate_newly_bound_empty(binding, &cursor)
        .expect("exact activation should validate");
    let mut request = dynamic_model_request();
    request.tools[0].description = "Changed after durable binding.".to_owned();
    let changed = AiCodexAppServerTurnInput::try_from_dynamic_request(request)
        .expect("changed definition remains structurally valid");
    assert!(matches!(
        pool.start_bound_dynamic_turn(
            binding,
            registration,
            opened,
            changed,
            Arc::new(FakeDynamicResponder),
        )
        .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::FrozenDefinitionMismatch
        ))
    ));
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn close_before_newly_bound_turn_prevents_business_content() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let registration = reasoning_registration("1.0.0", false);
    let cursor = pool
        .create_empty_thread(
            binding,
            registration.clone(),
            ModelReasoningEffort::High,
            Vec::new(),
            None,
        )
        .await
        .expect("empty thread should create");
    let opened = opened_session_with_effort(
        binding,
        &registration,
        cursor.clone(),
        ModelReasoningEffort::High,
    )
    .activate_newly_bound_empty(binding, &cursor)
    .expect("activation should validate");
    assert_eq!(
        pool.close_run(&binding, AiProviderRunCloseReason::Cancelled)
            .await
            .expect("exact cancellation should close the process"),
        AiProviderRunCloseOutcome::Closed
    );
    assert!(matches!(
        pool.start_bound_turn(
            binding,
            registration,
            opened,
            turn_with_effort(ModelReasoningEffort::High),
        )
        .await,
        Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::ProcessBindingMissing
        ))
    ));
    assert_eq!(counters.bound_turns.load(Ordering::SeqCst), 0);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
    assert_eq!(
        counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .as_slice(),
        &[ModelReasoningEffort::High]
    );
}
