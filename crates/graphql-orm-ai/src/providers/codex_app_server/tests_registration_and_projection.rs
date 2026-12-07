use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::StreamExt;
use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticCollectionBound, GraphqlSemanticExport,
    GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticRelationshipCardinality, GraphqlSemanticRelationshipDescriptor,
    GraphqlSemanticResultDisclosure, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    GraphqlSubscriptionConditionField, GraphqlSubscriptionConditionOperator,
    GraphqlSubscriptionObservationDescriptor, GraphqlSubscriptionReplayMode,
};
use serde_json::{Value, json};

use super::constants::*;
use super::protocol_actor::*;
use super::protocol_wire::*;
use super::provider::*;
use super::registration::*;
use super::run_pool::*;
use super::schema_projection::*;
use super::tests_support::*;
use super::turn_input::*;
use crate::{
    AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityCatalog,
    AiGraphqlQueryCapabilityLimits, AiGraphqlSubscriptionCapabilityCatalog,
    AiGraphqlSubscriptionCapabilityLimits, AiProvider, AiProviderCapabilitySessionBinding,
    AiProviderFailureCategory, AiToolCatalog, AiToolId, GraphqlExecutionTargetId,
    ModelContinuationMode, ModelInputBlock, ModelReasoningEffort, ModelReasoningEffortProfile,
    ModelRequest, ModelToolDefinition, ProviderDynamicToolResult, ProviderError, ProviderEvent,
    ProviderEventStream,
};

#[test]
fn registration_binds_supported_protocol_and_all_immutable_identity_members() {
    let first = registration("1.0.0");
    let same = registration("1.0.0");
    let changed = registration("2.0.0");
    assert_eq!(first.identity(), same.identity());
    assert_ne!(first.identity(), changed.identity());
    assert_ne!(first.identity(), dynamic_registration("1.0.0").identity());
    assert!(matches!(
        AiCodexAppServerRegistration::new(
            "profile-1",
            "model-1",
            "a".repeat(64),
            "1.0.0",
            "sandbox-empty",
            "future-protocol",
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn reasoning_effort_profile_and_session_fingerprints_are_registration_frozen() {
    let baseline = registration("1.0.0");
    let reviewed = reasoning_registration("1.0.0", false);
    assert_ne!(baseline.identity(), reviewed.identity());
    let profile = reviewed
        .reasoning_effort_profile()
        .expect("reasoning-effort profile should be registered");
    assert_eq!(profile.model(), "model-1");
    assert_eq!(profile.default(), ModelReasoningEffort::Medium);
    assert_eq!(profile.supported().len(), 6);

    let efforts = [
        ModelReasoningEffort::Unspecified,
        ModelReasoningEffort::None,
        ModelReasoningEffort::Low,
        ModelReasoningEffort::Medium,
        ModelReasoningEffort::High,
        ModelReasoningEffort::XHigh,
        ModelReasoningEffort::Max,
    ];
    let fingerprints = efforts
        .into_iter()
        .map(|effort| {
            reviewed
                .provider_session_fingerprint(effort)
                .expect("every reviewed effort should fingerprint")
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(fingerprints.len(), efforts.len());
    let subset = ModelReasoningEffortProfile::new(
        "model-1",
        [ModelReasoningEffort::Low, ModelReasoningEffort::Medium],
        ModelReasoningEffort::Medium,
    )
    .expect("Codex subset should validate");
    let subset_registration = (*registration("1.0.0"))
        .clone()
        .with_reasoning_effort_profile(subset)
        .expect("exact-model subset should bind");
    assert!(
        subset_registration
            .provider_session_fingerprint(ModelReasoningEffort::Low)
            .is_ok()
    );
    assert!(matches!(
        subset_registration.provider_session_fingerprint(ModelReasoningEffort::High),
        Err(ProviderError::Unsupported)
    ));
    let wrong_model = ModelReasoningEffortProfile::new(
        "other-model",
        [ModelReasoningEffort::Medium],
        ModelReasoningEffort::Medium,
    )
    .expect("standalone profile should validate");
    assert!(matches!(
        (*registration("1.0.0"))
            .clone()
            .with_reasoning_effort_profile(wrong_model),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn guarded_source_delivery_changes_identity_and_invalidates_old_capability_binding() {
    let base = dynamic_registration("1.0.0");
    let legacy_identity = base.identity().to_owned();
    let legacy_binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
    let admitted = (*base)
        .clone()
        .with_capability_session_binding(legacy_binding.clone())
        .unwrap();
    assert_eq!(admitted.identity(), legacy_identity);
    let guarded = admitted.with_guarded_tool_result_source_delivery();
    assert_ne!(guarded.identity(), legacy_identity);
    assert!(!guarded.admits_provider_session_fingerprint(legacy_binding.fingerprint()));
    assert!(
        guarded
            .clone()
            .with_capability_session_binding(legacy_binding)
            .is_err()
    );
    let new_binding = capability_session_binding(&guarded, ModelReasoningEffort::Unspecified);
    assert!(guarded.with_capability_session_binding(new_binding).is_ok());
}

#[test]
fn legacy_dynamic_factory_refuses_protected_source_capability() {
    let counters = Arc::new(Counters::new());
    let reviewed = (*dynamic_registration("1.0.0"))
        .clone()
        .with_guarded_tool_result_source_delivery();
    let provider = Arc::new(AiCodexAppServerProvider::new(
        Arc::new(reviewed),
        pool(counters.clone(), 1, 2),
    ));
    assert!(provider.capabilities().custom_tools);
    assert!(!provider.supports_tool_result_source_delivery());
    assert!(!provider.supports_tool_result_images());
    assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
}

#[test]
fn capability_session_admission_validates_the_embedded_registration_identity() {
    let base = dynamic_registration("1.0.0");
    let identity = base.identity().to_owned();
    let binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
    let admitted = (*base)
        .clone()
        .with_capability_session_binding(binding.clone())
        .expect("exact binding should be admitted");
    assert_eq!(admitted.identity(), identity);
    assert!(admitted.admits_provider_session_fingerprint(binding.fingerprint()));
    assert!(
        admitted.admits_provider_session_effort(
            binding.fingerprint(),
            ModelReasoningEffort::Unspecified,
        )
    );
    let changed = admitted.with_bootstrap_instructions(trusted_bootstrap());
    assert!(!changed.admits_provider_session_fingerprint(binding.fingerprint()));

    let eager = capability_session_binding_with_mode(
        &base,
        ModelReasoningEffort::Unspecified,
        crate::AiCapabilityDeliveryMode::EagerExact,
    );
    let eager_registration = (*base)
        .clone()
        .with_capability_session_binding(eager.clone())
        .expect("a frozen eager direct-tool binding should be admitted");
    assert!(eager_registration.admits_provider_session_effort(
        eager.fingerprint(),
        ModelReasoningEffort::Unspecified,
    ));

    let wrong_identity = AiProviderCapabilitySessionBinding::new(
        crate::AiCapabilityDeliveryMode::FixedBroker,
        "c".repeat(64),
        binding.static_bootstrap_tool_fingerprints().clone(),
        binding.provider_projection_version(),
        binding.model(),
        binding.reasoning_effort(),
        "f".repeat(64),
    )
    .expect("synthetic mismatched binding should be structurally valid");
    assert!(matches!(
        (*base)
            .clone()
            .with_capability_session_binding(wrong_identity),
        Err(ProviderError::InvalidConfiguration(_))
    ));

    let wrong_model = AiProviderCapabilitySessionBinding::new(
        crate::AiCapabilityDeliveryMode::FixedBroker,
        "c".repeat(64),
        binding.static_bootstrap_tool_fingerprints().clone(),
        binding.provider_projection_version(),
        "other-model",
        binding.reasoning_effort(),
        binding.registration_identity(),
    )
    .expect("synthetic mismatched binding should be structurally valid");
    assert!(matches!(
        (*base).clone().with_capability_session_binding(wrong_model),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn protocol_authors_only_the_closed_turn_start_effort_field() {
    let efforts = [
        ModelReasoningEffort::Unspecified,
        ModelReasoningEffort::None,
        ModelReasoningEffort::Low,
        ModelReasoningEffort::Medium,
        ModelReasoningEffort::High,
        ModelReasoningEffort::XHigh,
        ModelReasoningEffort::Max,
        ModelReasoningEffort::Ultra,
    ];
    for effort in efforts {
        let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
        let mut actor = initialized_protocol_actor();
        let create: Value = serde_json::from_slice(
            &actor
                .start_persistent_empty_thread("model-1", effort, &bootstrap, &[])
                .expect("empty thread should encode"),
        )
        .expect("thread frame should be JSON");
        assert!(create.pointer("/params/effort").is_none());
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-effort"}}}"#)
            .expect("thread response should bind");
        actor
            .accept(&thread_started_notification("thread-effort"))
            .expect("thread notification should bind");
        let mut input = turn();
        input.instructions.clear();
        input.reasoning_effort = effort;
        let start: Value = serde_json::from_slice(
            &actor
                .start_turn("thread-effort", &input)
                .expect("admitted effort should encode"),
        )
        .expect("turn frame should be JSON");
        assert_eq!(
            start.pointer("/params/effort").and_then(Value::as_str),
            effort.wire_value()
        );
        assert!(start.pointer("/params/reasoningEffort").is_none());
        assert_eq!(start.pointer("/params/summary"), Some(&json!("none")));
    }
}

#[test]
fn successive_stateless_threads_scope_effort_to_each_exact_thread() {
    let mut actor = initialized_protocol_actor();
    let mut first = turn();
    first.reasoning_effort = ModelReasoningEffort::High;
    actor
        .start_fresh_thread(&first)
        .expect("first stateless thread should start");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-stateless-1"}}}"#)
        .expect("first thread response should bind");
    actor
        .accept(&thread_started_notification("thread-stateless-1"))
        .expect("first thread notification should bind");
    let first_turn: Value = serde_json::from_slice(
        &actor
            .start_turn("thread-stateless-1", &first)
            .expect("first stateless turn should start"),
    )
    .expect("first turn frame should be JSON");
    assert_eq!(first_turn.pointer("/params/effort"), Some(&json!("high")));
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-stateless-1"}}}"#)
        .expect("first turn response should bind");
    actor
        .accept(&turn_started_notification(
            "thread-stateless-1",
            "turn-stateless-1",
        ))
        .expect("first turn notification should bind");
    actor
        .accept(&turn_completed_notification(
            "thread-stateless-1",
            "turn-stateless-1",
        ))
        .expect("first stateless turn should complete");

    let mut second = turn();
    second.reasoning_effort = ModelReasoningEffort::Max;
    actor
        .start_fresh_thread(&second)
        .expect("a new stateless thread may select a new admitted effort");
    actor
        .accept(br#"{"id":4,"result":{"thread":{"id":"thread-stateless-2"}}}"#)
        .expect("second thread response should bind");
    actor
        .accept(&thread_started_notification("thread-stateless-2"))
        .expect("second thread notification should bind");
    let second_turn: Value = serde_json::from_slice(
        &actor
            .start_turn("thread-stateless-2", &second)
            .expect("second stateless turn should start"),
    )
    .expect("second turn frame should be JSON");
    assert_eq!(second_turn.pointer("/params/effort"), Some(&json!("max")));
}

#[test]
fn retained_dynamic_create_resume_and_continuation_preserve_exact_effort() {
    let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
    let mut request = dynamic_model_request();
    request.reasoning_effort = ModelReasoningEffort::Medium;
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap)
        .expect("retained dynamic input should validate");
    let mut actor = initialized_protocol_actor();
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Medium,
            &bootstrap,
            input.tools(),
        )
        .expect("dynamic empty thread should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-effort"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-effort"))
        .expect("thread notification should bind");
    let first: Value = serde_json::from_slice(
        &actor
            .start_turn("thread-effort", &input)
            .expect("newly bound first turn should preserve effort"),
    )
    .expect("turn frame should be JSON");
    assert_eq!(first.pointer("/params/effort"), Some(&json!("medium")));
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-effort-1"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&turn_started_notification("thread-effort", "turn-effort-1"))
        .expect("turn notification should bind");
    actor
        .accept(&turn_completed_notification(
            "thread-effort",
            "turn-effort-1",
        ))
        .expect("first turn should complete");

    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-effort")
        .expect("retained cursor should validate");
    let mut substituted = input.clone();
    substituted.reasoning_effort = ModelReasoningEffort::High;
    assert!(matches!(
        actor.resume_thread(&cursor, &substituted),
        Err(ProviderError::Rejected)
    ));
    actor
        .resume_thread(&cursor, &input)
        .expect("exact effort should resume");
    actor
        .accept(br#"{"id":4,"result":{"thread":{"id":"thread-effort"}}}"#)
        .expect("resume response should bind");
    actor
        .accept(&thread_started_notification("thread-effort"))
        .expect("resume notification should bind");
    let continuation: Value = serde_json::from_slice(
        &actor
            .start_turn("thread-effort", &input)
            .expect("dynamic continuation should preserve effort"),
    )
    .expect("continuation frame should be JSON");
    assert_eq!(
        continuation.pointer("/params/effort"),
        Some(&json!("medium"))
    );
    assert_eq!(
        continuation.pointer("/params/environments"),
        Some(&json!([]))
    );
}

#[test]
fn retained_dynamic_readiness_probe_is_bootstrap_and_surface_bound() {
    let bootstrap = bootstrap_instructions();
    let tool = dynamic_tool();
    let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
        "model-1",
        &bootstrap,
        "Call the named readiness tool exactly once.",
        vec![tool.clone()],
        tool.tool_id.clone(),
        ModelReasoningEffort::Medium,
        128,
    )
    .expect("readiness input should validate");

    assert_eq!(input.model(), "model-1");
    assert_eq!(
        input.input(),
        &["Call the named readiness tool exactly once.".to_owned()]
    );
    assert_eq!(input.instructions(), bootstrap.blocks.as_slice());
    assert_eq!(input.tools(), &[tool]);
    assert_eq!(
        input.retained_bootstrap_fingerprint.as_deref(),
        Some(bootstrap.fingerprint())
    );
    assert_eq!(input.reasoning_effort(), ModelReasoningEffort::Medium);
    assert_eq!(input.maximum_output_tokens(), 128);

    assert!(matches!(
        AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
            "model-1",
            &bootstrap,
            "Call the named readiness tool exactly once.",
            Vec::new(),
            "missing.tool",
            ModelReasoningEffort::Medium,
            128,
        ),
        Err(ProviderError::InvalidRequest)
    ));
}

// Wire proof only: the coordinator owns preparation, egress, and approval persistence.
pub(super) fn actor_after_native_control_replies() -> (AiCodexAppServerProtocolActor, String) {
    let tool = dynamic_tool();
    let input =
        AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request()).unwrap();
    let mut actor = initialized_protocol_actor();
    let thread = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
    start_bound_dynamic_turn(&mut actor, &thread, &input, "turn-controls", 3);
    for (index, kind) in [
        crate::AiNativeToolControlKind::ApprovalPending,
        crate::AiNativeToolControlKind::ConsequentialCallsPaused,
    ]
    .into_iter()
    .enumerate()
    {
        let id = 100 + index as u64;
        let call_id = format!("control-{index}");
        let mut item = json!({"type":"dynamicToolCall","id":call_id,
            "arguments":{"Limit":3},"namespace":null,"tool":tool.provider_name,
            "status":"inProgress"});
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId":thread,"turnId":"turn-controls","startedAtMs":1,"item":item
                }),
            ))
            .unwrap();
        let frame = serde_json::to_vec(&json!({"id":id,"method":"item/tool/call","params":{
            "threadId":thread,"turnId":"turn-controls","callId":call_id,
            "namespace":null,"tool":tool.provider_name,"arguments":{"Limit":3}
        }}))
        .unwrap();
        let AiCodexAppServerInbound::DynamicToolCall { call, .. } = actor.accept(&frame).unwrap()
        else {
            panic!("expected the exact offered callback")
        };
        let value = kind.model_value();
        let result = ProviderDynamicToolResult::new(&call, value.clone()).unwrap();
        let response: Value =
            serde_json::from_slice(&actor.dynamic_tool_response(id, &result).unwrap()).unwrap();
        assert_eq!(response["id"], id);
        assert_eq!(response["result"]["success"], true);
        let content = response["result"]["contentItems"].clone();
        let decoded: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(decoded, value);
        assert_eq!(decoded["effectExecuted"], false);
        assert_eq!(decoded["retryAllowed"], false);
        item["status"] = json!("completed");
        item["success"] = json!(true);
        item["contentItems"] = content;
        actor
            .accept(&lifecycle_notification(
                "item/completed",
                json!({
                    "threadId":thread,"turnId":"turn-controls","completedAtMs":2,"item":item
                }),
            ))
            .unwrap();
        assert!(actor.dynamic_tool_response(id, &result).is_err());
        assert!(
            actor.accept(&frame).is_err(),
            "control replies never authorize replay"
        );
    }
    (actor, thread)
}

#[test]
fn native_approval_control_wire_replies_allow_only_normal_settlement() {
    let (mut actor, thread) = actor_after_native_control_replies();
    for (method, timestamp) in [
        ("item/started", "startedAtMs"),
        ("item/completed", "completedAtMs"),
    ] {
        let mut params = json!({"threadId":thread,"turnId":"turn-controls",
            "item":{"id":"pending-message","type":"agentMessage","text":"Awaiting approval."}});
        params[timestamp] = json!(3);
        actor
            .accept(&lifecycle_notification(method, params))
            .unwrap();
    }
    actor
        .accept(&token_usage_notification(&thread, "turn-controls"))
        .unwrap();
    actor
        .accept(&turn_completed_notification(&thread, "turn-controls"))
        .unwrap();
    assert!(actor.active_turn_id.is_none());
}

pub(super) fn sleep_notification(thread: &str, method: &str, duration: Value) -> Vec<u8> {
    let timestamp = if method == "item/started" {
        "startedAtMs"
    } else {
        "completedAtMs"
    };
    let mut params = json!({"threadId":thread,"turnId":"turn-controls",
        "item":{"id":"sleep-one","type":"sleep","durationMs":duration}});
    params[timestamp] = json!(3);
    lifecycle_notification(method, params)
}

#[test]
fn native_sleep_after_approval_receipt_allows_settlement_without_execution() {
    let (mut actor, thread) = actor_after_native_control_replies();
    for method in ["item/started", "item/completed"] {
        assert!(matches!(
            actor
                .accept(&sleep_notification(&thread, method, json!(1000)))
                .unwrap(),
            AiCodexAppServerInbound::Notification { .. }
        ));
    }
    actor
        .accept(&token_usage_notification(&thread, "turn-controls"))
        .unwrap();
    actor
        .accept(&turn_completed_notification(&thread, "turn-controls"))
        .unwrap();
    assert!(actor.active_turn_id.is_none());
    assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
    assert!(actor.pending_dynamic_requests.is_empty());
}

#[test]
fn native_sleep_rejects_malformed_duration_and_extra_payloads() {
    for duration in [
        Value::Null,
        json!(-1),
        json!(1.5),
        json!("1000"),
        json!({}),
        json!(1e30),
    ] {
        let (mut actor, thread) = actor_after_native_control_replies();
        assert!(
            actor
                .accept(&sleep_notification(&thread, "item/started", duration))
                .is_err()
        );
        assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
    }
    for extra in ["command", "content", "arguments", "tool"] {
        let (mut actor, thread) = actor_after_native_control_replies();
        let mut frame: Value =
            serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                .unwrap();
        frame["params"]["item"][extra] = json!("must-not-cross-boundary");
        assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
    }
}

#[test]
fn native_sleep_requires_exact_turn_timestamp_and_matching_completion() {
    for path in [
        "/params/threadId",
        "/params/turnId",
        "/params/startedAtMs",
        "/params/item/id",
    ] {
        let (mut actor, thread) = actor_after_native_control_replies();
        let mut frame: Value =
            serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                .unwrap();
        *frame.pointer_mut(path).unwrap() = if path.ends_with("startedAtMs") {
            json!(0)
        } else if path.ends_with("item/id") {
            json!("")
        } else {
            json!("wrong-correlation")
        };
        assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
    }
    let (mut actor, thread) = actor_after_native_control_replies();
    assert!(
        actor
            .accept(&sleep_notification(&thread, "item/completed", json!(1000)))
            .is_err()
    );
    let start = sleep_notification(&thread, "item/started", json!(1000));
    actor.accept(&start).unwrap();
    assert!(actor.accept(&start).is_err());
    // The documented metadata may differ at completion; only item/turn
    // identity binds the lifecycle, never a model-authored duration.
    actor
        .accept(&sleep_notification(&thread, "item/completed", json!(2000)))
        .unwrap();
    assert!(
        actor
            .accept(&sleep_notification(&thread, "item/completed", json!(1000)))
            .is_err()
    );
    assert!(actor.accept(&start).is_err());
}

#[test]
fn native_sleep_retains_frame_and_lifecycle_bounds_and_no_server_requests() {
    let (mut actor, thread) = actor_after_native_control_replies();
    let frame = sleep_notification(&thread, "item/started", json!(1000));
    actor.maximum_frame_bytes = frame.len() - 1;
    assert!(actor.accept(&frame).is_err());
    actor.maximum_frame_bytes = MAXIMUM_FRAME_BYTES;
    actor.accepted_item_lifecycle_starts = MAXIMUM_TEXT_BLOCKS;
    assert!(actor.accept(&frame).is_err());
    let (mut actor, thread) = actor_after_native_control_replies();
    let mut frame: Value =
        serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000))).unwrap();
    frame["id"] = json!(900);
    assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
}

#[tokio::test]
async fn native_sleep_notification_cannot_extend_absolute_turn_deadline() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let entry = pool.entry(binding, registration("1.0.0")).await.unwrap();
    entry.turn_active.store(true, Ordering::Release);
    let (mut actor, thread) = actor_after_native_control_replies();
    let source: ProviderEventStream = Box::pin(async_stream::try_stream! {
        actor.accept(&sleep_notification(&thread, "item/started", json!(u64::MAX)))?;
        // Real process adapters ignore the validated display notification
        // and remain pending until provider output or the outer deadline.
        std::future::pending::<()>().await;
        yield ProviderEvent::ResponseCompleted { response_id: None };
    });
    let mut guarded = pool
        .guard_turn_stream(
            binding,
            entry,
            tokio::time::Instant::now() + Duration::from_millis(20),
            source,
        )
        .unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(1), guarded.next())
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        Some(Err(ProviderError::Classified(
            AiProviderFailureCategory::Timeout
        )))
    ));
    assert!(pool.inner.entries.lock().await.is_empty());
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
    // The yielded error stream still owns its guard until the caller drops
    // it; final kill-on-drop follows the ordinary adapter lifetime.
    drop(guarded);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
}

#[test]
fn native_sleep_does_not_grant_completion_or_block_exact_interruption() {
    let (mut actor, thread) = actor_after_native_control_replies();
    // The schema's full u64 metadata range does not extend the external
    // absolute turn deadline or cause a host-side sleep.
    actor
        .accept(&sleep_notification(
            &thread,
            "item/started",
            json!(u64::MAX),
        ))
        .unwrap();
    assert!(
        actor
            .accept(&turn_completed_notification(&thread, "turn-controls"))
            .is_err()
    );
    let interrupted: Value =
        serde_json::from_slice(&actor.interrupt_turn(&thread, "turn-controls").unwrap()).unwrap();
    assert_eq!(interrupted["method"], "turn/interrupt");
    assert_eq!(interrupted["params"]["turnId"], "turn-controls");
    let mut finished: Value =
        serde_json::from_slice(&turn_completed_notification(&thread, "turn-controls")).unwrap();
    finished["params"]["turn"]["status"] = json!("interrupted");
    actor
        .accept(&serde_json::to_vec(&finished).unwrap())
        .unwrap();
    assert!(actor.active_turn_id.is_none());
    assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
}

#[test]
fn native_approval_control_wire_reply_does_not_admit_unreviewed_items() {
    // Names are from installed Codex 0.156.1's generated ThreadItem schema.
    // Schema presence alone never grants these native capabilities.
    for kind in [
        "hookPrompt",
        "functionCallOutput",
        "subAgentActivity",
        "imageView",
        "imageGeneration",
        "enteredReviewMode",
        "exitedReviewMode",
        "unknownCanary",
    ] {
        let (mut actor, thread) = actor_after_native_control_replies();
        assert!(
            actor
                .accept(&lifecycle_notification(
                    "item/started",
                    json!({
                        "threadId":thread,"turnId":"turn-controls","startedAtMs":3,
                        "item":{"id":"unreviewed","type":kind}
                    })
                ))
                .is_err(),
            "unreviewed item {kind} must remain rejected after a no-effect reply"
        );
        assert!(actor.active_turn_id.is_some());
    }
}

#[test]
fn schema_invalid_dynamic_request_can_be_corrected_in_the_same_turn() {
    let tool = dynamic_tool();
    let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
    let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
        "model-1",
        &bootstrap,
        "Call the supplied count tool.",
        vec![tool.clone()],
        tool.tool_id.clone(),
        ModelReasoningEffort::Unspecified,
        128,
    )
    .unwrap();
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-correction", 3);
    for (request_id, arguments, invalid) in [
        (10, json!({"Limit":"wrong-type"}), true),
        (11, json!({"Limit":3}), false),
    ] {
        let call_id = format!("call-{request_id}");
        let item = json!({"arguments":arguments,"id":call_id,"namespace":null,
            "status":"inProgress","tool":tool.provider_name,"type":"dynamicToolCall"});
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "item":item,"startedAtMs":1,"threadId":thread_id,"turnId":"turn-correction"
                }),
            ))
            .expect("a model mistake in a known lifecycle is not a protocol violation");
        let frame =
            serde_json::to_vec(&json!({"id":request_id,"method":"item/tool/call","params":{
                "arguments":arguments,"callId":call_id,"namespace":null,"threadId":thread_id,
                "tool":tool.provider_name,"turnId":"turn-correction"
            }}))
            .unwrap();
        let result = match actor.accept(&frame).unwrap() {
            AiCodexAppServerInbound::InvalidDynamicToolCall { call, .. } if invalid => {
                assert_eq!(call.rejected_arguments(), &arguments);
                assert!(!format!("{call:?}").contains("wrong-type"));
                ProviderDynamicToolResult::persisted(
                    call.call_id().to_owned(),
                    call.tool_id().to_owned(),
                    crate::AiApplicationToolFailureEnvelope::new(
                        crate::AiApplicationToolFailureCode::InvalidArguments,
                    )
                    .to_json(),
                )
                .unwrap()
            }
            AiCodexAppServerInbound::DynamicToolCall { call, .. } if !invalid => {
                ProviderDynamicToolResult::new(&call, json!({"count":3})).unwrap()
            }
            _ => panic!("invalid arguments must never become an executable call"),
        };
        actor.dynamic_tool_response(request_id, &result).unwrap();
        let mut completed = item;
        completed["status"] = json!("completed");
        completed["success"] = json!(true);
        completed["contentItems"] = json!([]);
        actor.accept(&lifecycle_notification("item/completed", json!({
            "item":completed,"completedAtMs":2,"threadId":thread_id,"turnId":"turn-correction"
        }))).unwrap();
        assert!(actor.dynamic_tool_response(request_id, &result).is_err());
        assert!(
            actor.accept(&frame).is_err(),
            "a completed callback cannot be replayed"
        );
    }
}

#[test]
fn retained_dynamic_readiness_response_is_fixed_exact_and_settleable() {
    let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
    let tool = dynamic_tool();
    let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
        "model-1",
        &bootstrap,
        "Call inventory_count once with Limit 3.",
        vec![tool.clone()],
        tool.tool_id.clone(),
        ModelReasoningEffort::Unspecified,
        128,
    )
    .expect("readiness input should validate");
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-readiness-1", 3);

    let started = lifecycle_notification(
        "item/started",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "id": "call-readiness-1",
                "namespace": null,
                "status": "inProgress",
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "startedAtMs": 1,
            "threadId": thread_id,
            "turnId": "turn-readiness-1"
        }),
    );
    actor
        .accept(&started)
        .expect("readiness lifecycle should start");
    let request = serde_json::to_vec(&json!({
        "id": 0,
        "method": "item/tool/call",
        "params": {
            "arguments": {"Limit": 3},
            "callId": "call-readiness-1",
            "namespace": null,
            "threadId": thread_id,
            "tool": "inventory_count",
            "turnId": "turn-readiness-1"
        }
    }))
    .expect("readiness call should encode");
    assert!(matches!(
        actor.accept(&request),
        Ok(AiCodexAppServerInbound::DynamicToolCall { request_id: 0, .. })
    ));

    let response = String::from_utf8(
        actor
            .dynamic_tool_readiness_response(0)
            .expect("exact readiness call should receive the fixed response"),
    )
    .expect("readiness response should be UTF-8");
    assert!(response.contains("\\\"ready\\\":true"));
    assert!(!response.contains("count"));
    assert!(matches!(
        actor.dynamic_tool_readiness_response(0),
        Err(ProviderError::Rejected)
    ));

    let completed = lifecycle_notification(
        "item/completed",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "contentItems": [{"type": "inputText", "text": "{\"ready\":true}"}],
                "durationMs": 2,
                "id": "call-readiness-1",
                "namespace": null,
                "status": "completed",
                "success": true,
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "completedAtMs": 3,
            "threadId": thread_id,
            "turnId": "turn-readiness-1"
        }),
    );
    actor
        .accept(&completed)
        .expect("fixed readiness result should settle");
    actor
        .accept(&turn_completed_notification(&thread_id, "turn-readiness-1"))
        .expect("readiness turn should complete");
    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id)
        .expect("readiness cursor should validate");
    actor
        .delete_thread(&cursor)
        .expect("settled readiness thread should be deletable");
}

#[test]
fn retained_bootstrap_is_static_registration_bound_and_active_on_first_turn() {
    let bootstrap = bootstrap_instructions();
    let without_bootstrap = dynamic_registration("1.0.0");
    let with_bootstrap = AiCodexAppServerRegistration::new(
        "profile-1",
        "model-1",
        "a".repeat(64),
        "1.0.0",
        "sandbox-empty",
        AI_CODEX_APP_SERVER_PROTOCOL_V2,
    )
    .expect("registration should validate")
    .with_launch_profile(
        AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
            AiCodexAppServerModelToolMode::Direct,
        )
        .expect("direct profile should validate"),
    )
    .with_bootstrap_instructions(bootstrap.clone());
    assert_ne!(without_bootstrap.identity(), with_bootstrap.identity());

    let mut actor = initialized_protocol_actor();
    let frame = actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &bootstrap,
            &[dynamic_tool()],
        )
        .expect("static bootstrap thread should encode");
    let value: Value = serde_json::from_slice(&frame).expect("frame should be JSON");
    assert_eq!(
        value.pointer("/params/developerInstructions"),
        Some(&Value::String(
            "Use the exact registered application tool when it is required to answer the request."
                .to_owned(),
        ))
    );
    assert!(value.pointer("/params/input").is_none());
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-bootstrap"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-bootstrap"))
        .expect("thread notification should bind");

    let mut request = dynamic_model_request();
    request.instructions.clear();
    let input =
        AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request.clone(), &bootstrap)
            .expect("registration bootstrap should project into retained input");
    actor
        .start_turn("thread-bootstrap", &input)
        .expect("first bound turn should retain the static bootstrap");

    request.instructions = vec!["request-local replacement".to_owned()];
    assert!(matches!(
        AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap),
        Err(ProviderError::Rejected)
    ));
    let mut exact_bootstrap = dynamic_model_request();
    exact_bootstrap.instructions = vec![
        "Use the exact registered application tool when it is required to answer the request."
            .to_owned(),
    ];
    AiCodexAppServerTurnInput::try_from_retained_dynamic_request(exact_bootstrap, &bootstrap)
        .expect("an exact registration bootstrap copy is not request-local");
    assert!(AiCodexAppServerBootstrapInstructions::from_static(&["bad\0text"]).is_err());
}

#[test]
fn canonical_generated_schema_projects_closed_bounds_for_codex() {
    let tool = dynamic_tool();
    assert_eq!(
        tool.parameters.pointer("/$schema").and_then(Value::as_str),
        Some("https://json-schema.org/draft/2020-12/schema")
    );
    assert_eq!(
        tool.parameters
            .pointer("/properties/Limit/minimum")
            .and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        tool.parameters
            .pointer("/properties/Limit/maximum")
            .and_then(Value::as_i64),
        Some(25)
    );
    let projected = project_codex_dynamic_tools(std::slice::from_ref(&tool))
        .expect("canonical generated schema should project");
    let schema = &projected.protocol_values[0]["inputSchema"];
    assert!(schema.get("$schema").is_none());
    assert!(schema.pointer("/properties/Limit/minimum").is_none());
    assert!(schema.pointer("/properties/Limit/maximum").is_none());
    let description = schema
        .pointer("/properties/Limit/description")
        .and_then(Value::as_str)
        .expect("Codex projection should preserve constraints semantically");
    assert!(description.contains("minimum 1"));
    assert!(description.contains("maximum 25"));

    let mut reordered = tool.clone();
    reordered.parameters = json!({
        "additionalProperties": false,
        "required": ["Limit"],
        "properties": {
            "Limit": {
                "maximum": 25,
                "minimum": 1,
                "description": "Maximum records to consider",
                "type": "integer"
            }
        },
        "type": "object",
        "$schema": "https://json-schema.org/draft/2020-12/schema"
    });
    let reordered_projection = project_codex_dynamic_tools(&[reordered])
        .expect("object-key ordering must not alter projection");
    assert_eq!(projected.fingerprints, reordered_projection.fingerprints);

    let mut substituted = tool;
    substituted.fingerprint = "f".repeat(64);
    let substituted_projection = project_codex_dynamic_tools(&[substituted])
        .expect("syntactically valid substituted descriptor should project distinctly");
    assert_ne!(projected.fingerprints, substituted_projection.fingerprints);
}

#[test]
fn fixed_broker_definitions_project_their_nullable_scalar_unions_for_codex() {
    let definitions = crate::capability_broker_definitions();
    assert_eq!(definitions.len(), 4);
    let projected = project_codex_dynamic_tools(&definitions)
        .expect("every crate-authored fixed broker schema should project");
    assert_eq!(projected.protocol_values.len(), 4);
    let describe_type = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_describe_type")))
        .expect("describe_type projection should exist");
    assert_eq!(
        describe_type.pointer("/inputSchema/required"),
        Some(&json!(["loadedReference", "type"]))
    );

    let discover = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_discover")))
        .expect("discover projection should exist");
    assert_eq!(
        discover.pointer("/inputSchema/properties/namespace/type"),
        Some(&json!(["string", "null"]))
    );
    assert_eq!(
        discover.pointer("/inputSchema/properties/kind/enum"),
        Some(&json!([
            "generated_query",
            "generated_entity",
            "reviewed_static",
            null
        ]))
    );

    let execute = projected
        .protocol_values
        .iter()
        .find(|tool| tool.get("name") == Some(&json!("graphql_capabilities_execute")))
        .expect("execute projection should exist");
    assert_eq!(
        execute.pointer("/inputSchema/properties/arguments/items/properties/value/type"),
        Some(&json!(["string", "integer", "number", "boolean", "null"]))
    );
    assert_eq!(
        execute.pointer("/inputSchema/properties/maximumItems/type"),
        Some(&json!(["integer", "null"]))
    );
    assert_eq!(
        execute.pointer("/inputSchema/required"),
        Some(&json!(["loadedReference", "selections"]))
    );
    assert!(
        jsonschema::validator_for(&execute["inputSchema"])
            .expect("projected execute schema")
            .is_valid(&json!({
                "loadedReference": "b".repeat(64),
                "selections": ["records.id"]
            }))
    );
    assert!(
        execute
            .pointer("/inputSchema/properties/maximumItems/description")
            .and_then(Value::as_str)
            .is_some_and(|description| {
                description.contains("minimum 1") && description.contains("maximum 10000")
            })
    );
    for tool in &projected.protocol_values {
        jsonschema::validator_for(&tool["inputSchema"])
            .expect("projected fixed broker schema should remain valid JSON Schema");
    }
}

#[test]
fn codex_nullable_scalar_union_projection_rejects_widened_or_malformed_shapes() {
    for malformed in [
        json!({"type": ["null"]}),
        json!({"type": ["string", "integer"]}),
        json!({"type": ["string", "string", "null"]}),
        json!({"type": ["object", "null"]}),
        json!({
            "type": ["string", "null"],
            "properties": {},
            "additionalProperties": false
        }),
        json!({"type": ["boolean", "null"], "minimum": 1}),
        json!({"type": ["integer", "null"], "enum": ["not-an-integer", null]}),
        json!({"type": ["string", "null"], "enum": [false, null]}),
    ] {
        assert!(matches!(
            project_codex_schema_node(&malformed, 0),
            Err(ProviderError::Rejected)
        ));
    }
}

#[test]
fn finite_relational_query_plan_projects_without_generic_schema_passthrough() {
    let tool = ModelToolDefinition {
        tool_id: "inventory.query.records.auto".to_owned(),
        provider_name: "inventory_records".to_owned(),
        fingerprint: "a".repeat(64),
        description: "Read reviewed inventory records.".to_owned(),
        parameters: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "arguments": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "anyOf": [
                                { "type": "string", "maxLength": 80 },
                                { "type": "null" }
                            ]
                        }
                    },
                    "required": [],
                    "additionalProperties": false
                },
                "fields": {
                    "type": "array",
                    "items": { "type": "string", "enum": ["id", "name"] },
                    "uniqueItems": true,
                    "maxItems": 2
                },
                "relationships": {
                    "type": "object",
                    "properties": {
                        "children": {
                            "type": "object",
                            "properties": {
                                "fields": {
                                    "type": "array",
                                    "items": { "type": "string", "enum": ["id"] },
                                    "maxItems": 1,
                                    "uniqueItems": true
                                },
                                "maximumItems": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "maximum": 25
                                }
                            },
                            "required": ["fields", "maximumItems"],
                            "additionalProperties": false
                        }
                    },
                    "required": [],
                    "additionalProperties": false
                }
            },
            "required": ["arguments", "fields", "relationships"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    };
    let projected = project_codex_dynamic_tools(&[tool])
        .expect("finite nested capability schema should project");
    let schema = &projected.protocol_values[0]["inputSchema"];
    assert_eq!(
        schema
            .pointer("/properties/relationships/properties/children/type")
            .and_then(Value::as_str),
        Some("object")
    );
    assert_eq!(
        schema
            .pointer("/properties/fields/items/enum/1")
            .and_then(Value::as_str),
        Some("name")
    );
    assert!(
        schema
            .pointer(
                "/properties/relationships/properties/children/properties/maximumItems/description"
            )
            .and_then(Value::as_str)
            .is_some_and(|description| description.contains("maximum 25"))
    );
    assert!(!schema.to_string().contains("anyOf"));
}

fn named_semantic_type(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
    GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
}

fn exportable_scalar_field(
    name: &str,
    classification: GraphqlSemanticClassification,
) -> GraphqlSemanticFieldMetadata {
    GraphqlSemanticFieldMetadata {
        field_name: name.to_owned(),
        description: format!("Reviewed public {name}."),
        type_ref: named_semantic_type("String", false),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    }
}

pub(super) fn generated_relational_query_surface() -> (
    crate::AiGraphqlQueryCapabilityCatalog,
    AiToolCatalog,
    ModelToolDefinition,
    Value,
) {
    const SDL: &str = r#"
        schema { query: Query }
        type Query { ReadParent(id: ID!): Parent! }
        type Parent {
          id: String!
          name: String!
          children(page: PageInput): ChildConnection!
        }
        type Child { id: String!, label: String! }
        type ChildConnection { edges: [ChildEdge!]!, pageInfo: PageInfo! }
        type ChildEdge { node: Child!, cursor: String! }
        type PageInfo { totalCount: Int!, hasNextPage: Boolean! }
        input PageInput { limit: Int, offset: Int }
    "#;
    let child = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Child".to_owned(),
        description: "A bounded child record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("label", GraphqlSemanticClassification::Confidential),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A reviewed parent record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
            GraphqlSemanticFieldMetadata {
                field_name: "children".to_owned(),
                description: "Bounded related child records.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::list(
                    false,
                    Some(10),
                    GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, false),
                ),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: Some(GraphqlSemanticRelationshipDescriptor {
                    target: "Child".to_owned(),
                    cardinality: GraphqlSemanticRelationshipCardinality::Many,
                    arguments: vec![GraphqlSemanticArgumentDescriptor {
                        graphql_name: "page".to_owned(),
                        description: "Bounded relationship page.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            "PageInput",
                            GraphqlSemanticTypeKind::Object,
                            true,
                        ),
                    }],
                    collection_bound: Some(GraphqlSemanticCollectionBound::pageable("page")),
                }),
                classification: GraphqlSemanticClassification::Confidential,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: true,
            },
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "ReadParent",
        "Read one reviewed parent record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Exact public parent identity.".to_owned(),
            type_ref: named_semantic_type("ID", false),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("relational query semantics should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [parent, child],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("relational semantic catalogue should validate");
    let compiled = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("relational target should validate"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("relational query capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_query_capability_catalog(&compiled)
        .expect("relational query catalogue should register");
    let capability = compiled
        .capabilities()
        .next()
        .expect("relational query capability should exist");
    let definition = catalog
        .query_capability_model_definition(capability.id(), "read_parent")
        .expect("relational query definition should project");
    let plan = json!({
        "arguments": { "id": "parent-1" },
        "selections": ["id", "name", "children.id", "children.label"],
        "relationshipArguments": { "children": {} },
        "relationshipMaximumItems": { "children": 2 }
    });
    (compiled, catalog, definition, plan)
}

fn generated_scalar_query_definition() -> ModelToolDefinition {
    const SDL: &str = r#"
        schema { query: Query }
        type Query { Health: String! }
    "#;
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "Health",
        "Read bounded public health status.",
        Vec::new(),
        named_semantic_type("String", false),
        true,
    )
    .expect("scalar query semantics should validate")
    .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
        GraphqlSemanticClassification::Public,
        GraphqlSemanticExport::Exportable,
    ))
    .expect("scalar result disclosure should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("scalar semantic catalogue should validate");
    let compiled = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("scalar target should validate"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("scalar query capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_query_capability_catalog(&compiled)
        .expect("scalar query catalogue should register");
    catalog
        .query_capability_model_definition(
            compiled
                .capabilities()
                .next()
                .expect("scalar query capability should exist")
                .id(),
            "health_status",
        )
        .expect("scalar query definition should project")
}

fn generated_automatic_mutation_definition() -> ModelToolDefinition {
    const SDL: &str = r#"
        schema { query: Query, mutation: Mutation }
        type Query { Health: String! }
        type Mutation { CreateParent(input: ParentMutationInput!): Parent! }
        type Parent { id: String!, name: String! }
        input ParentMutationInput { name: String! }
    "#;
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A reviewed parent record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let mutation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "CreateParent",
        "Create one reviewed parent record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "input".to_owned(),
            description: "Reviewed parent mutation input.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "ParentMutationInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("mutation semantics should validate")
    .with_ai_mutation_execution(AiMutationExecutionPolicy::Automatic)
    .expect("automatic mutation classification should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [parent],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [mutation],
    )
    .expect("mutation semantic catalogue should validate");
    let compiled = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("mutation target should validate"),
        SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        crate::AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            crate::AiCustomInputDisclosure::new()
                .with_exportable_field("ParentMutationInput", "name")
                .expect("handwritten input field should be declared"),
        ),
    )
    .expect("automatic mutation capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_mutation_capability_catalog(&compiled)
        .expect("mutation catalogue should register");
    catalog
        .mutation_capability_model_definition(
            compiled
                .capabilities()
                .next()
                .expect("automatic mutation should exist")
                .id(),
            "create_parent",
        )
        .expect("mutation definition should project")
}

fn generated_subscription_definition() -> ModelToolDefinition {
    const SDL: &str = r#"
        schema { query: Query, subscription: Subscription }
        type Query { Health: Boolean! }
        type Subscription { ParentChanged: Parent! }
        type Parent { id: String!, name: String! }
    "#;
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A reviewed parent event.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            exportable_scalar_field("id", GraphqlSemanticClassification::Internal),
            exportable_scalar_field("name", GraphqlSemanticClassification::Confidential),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let subscription = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "ParentChanged",
        "Observe reviewed parent changes.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("subscription semantics should validate")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: vec![GraphqlSubscriptionConditionField {
            field_name: "id".to_owned(),
            operators: vec![GraphqlSubscriptionConditionOperator::Equal],
        }],
    })
    .expect("replayable subscription should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [parent],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [subscription],
    )
    .expect("subscription semantic catalogue should validate");
    let compiled = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("subscription target should validate"),
        SDL,
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("subscription capabilities should compile");
    let mut catalog = AiToolCatalog::new();
    catalog
        .register_subscription_capability_catalog(&compiled)
        .expect("subscription catalogue should register");
    catalog
        .subscription_capability_model_definition(
            compiled
                .capabilities()
                .next()
                .expect("subscription capability should exist")
                .id(),
            "parent_changed",
        )
        .expect("subscription definition should project")
}

fn closed_object_schema(required: Option<Value>) -> Value {
    let mut schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "optional": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    });
    if let Some(required) = required {
        schema
            .as_object_mut()
            .expect("fixture schema should be an object")
            .insert("required".to_owned(), required);
    }
    schema
}

fn assert_projected_objects_are_closed(schema: &Value) {
    match schema {
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("object") {
                assert_eq!(
                    object.get("additionalProperties"),
                    Some(&Value::Bool(false))
                );
                let required = object
                    .get("required")
                    .and_then(Value::as_array)
                    .expect("projected objects must emit a required array");
                let properties = object
                    .get("properties")
                    .and_then(Value::as_object)
                    .expect("projected objects must emit properties");
                let mut names = BTreeSet::new();
                for value in required {
                    let name = value.as_str().expect("required names must be strings");
                    assert!(properties.contains_key(name));
                    assert!(names.insert(name));
                }
            }
            for value in object.values() {
                assert_projected_objects_are_closed(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                assert_projected_objects_are_closed(value);
            }
        }
        _ => {}
    }
}

#[test]
fn compact_generated_query_projects_closed_maps_and_exact_selection_paths() {
    let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
    assert_eq!(
        definition
            .parameters
            .pointer("/properties/relationshipArguments/additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        definition
            .parameters
            .pointer("/properties/relationshipMaximumItems/additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert!(
        definition
            .parameters
            .pointer("/properties/selections/items/enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.contains(&json!("children.id")))
    );
    assert!(
        definition
            .parameters
            .pointer("/properties/selections/items/oneOf")
            .is_none()
    );

    let projected = project_codex_dynamic_tools(std::slice::from_ref(&definition))
        .expect("canonical generated query schema should project");
    let schema = &projected.protocol_values[0]["inputSchema"];
    assert_eq!(
        schema.pointer("/properties/relationshipArguments/required"),
        Some(&json!([]))
    );
    assert_eq!(
        schema.pointer("/properties/relationshipArguments/additionalProperties"),
        Some(&Value::Bool(false))
    );
    assert!(
        schema
            .pointer("/properties/selections/items/enum")
            .and_then(Value::as_array)
            .is_some_and(|values| values.contains(&json!("children.id")))
    );
    assert_projected_objects_are_closed(schema);

    let scalar = generated_scalar_query_definition();
    assert!(
        scalar
            .parameters
            .pointer("/properties/selections")
            .is_none()
    );
    assert!(
        scalar
            .parameters
            .pointer("/properties/relationshipArguments")
            .is_none()
    );
    let scalar_projected = project_codex_dynamic_tools(std::slice::from_ref(&scalar))
        .expect("scalar generated query empty objects should project");
    assert!(
        scalar_projected.protocol_values[0]
            .pointer("/inputSchema/properties/selections")
            .is_none()
    );
    assert_projected_objects_are_closed(&scalar_projected.protocol_values[0]["inputSchema"]);

    let compiled = catalog
        .compile_query_capability(
            &AiToolId::parse(&definition.tool_id).expect("capability ID should parse"),
            &definition.fingerprint,
            plan,
        )
        .expect("nested generated relationship plan should compile");
    assert!(compiled.descriptor().document.contains("children"));
}

#[test]
fn generated_and_mixed_definition_sets_start_persistent_empty_threads() {
    let (_, _, generated, _) = generated_relational_query_surface();
    let static_tool = dynamic_tool();
    let mut generated_only = initialized_protocol_actor();
    let _ = start_bound_dynamic_thread(&mut generated_only, std::slice::from_ref(&generated));

    let mut mixed = initialized_protocol_actor();
    let mixed_tools = [static_tool, generated];
    let create = String::from_utf8(
        mixed
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                &mixed_tools,
            )
            .expect("mixed static and generated definitions should start"),
    )
    .expect("create frame should be UTF-8");
    assert!(create.contains("\"dynamicTools\""));
    assert!(create.contains("inventory_count"));
    assert!(create.contains("read_parent"));
}

#[test]
fn generated_nested_plan_follows_catalog_definition_dynamic_call_and_compile_path() {
    let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&definition));
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![definition.clone()],
            ..model_request()
        },
        &AiCodexAppServerBootstrapInstructions::disabled(),
    )
    .expect("generated query retained input should validate");
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-1", 3);

    let started = lifecycle_notification(
        "item/started",
        json!({
            "item": {
                "arguments": plan,
                "id": "call-generated-1",
                "namespace": null,
                "status": "inProgress",
                "tool": "read_parent",
                "type": "dynamicToolCall"
            },
            "startedAtMs": 1,
            "threadId": thread_id,
            "turnId": "turn-generated-1"
        }),
    );
    assert!(matches!(
        actor.accept(&started),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: false,
            ..
        })
    ));

    let request = serde_json::to_vec(&json!({
        "id": 0,
        "method": "item/tool/call",
        "params": {
            "arguments": plan,
            "callId": "call-generated-1",
            "namespace": null,
            "threadId": thread_id,
            "tool": "read_parent",
            "turnId": "turn-generated-1"
        }
    }))
    .expect("generated query call should encode");
    let (request_id, call) = match actor
        .accept(&request)
        .expect("canonical generated nested plan should be admitted")
    {
        AiCodexAppServerInbound::DynamicToolCall {
            request_id, call, ..
        } => (request_id, call),
        other => panic!("unexpected inbound: {other:?}"),
    };
    assert_eq!(call.tool_id(), definition.tool_id);
    assert_eq!(call.tool_fingerprint(), definition.fingerprint);
    let compiled = catalog
        .compile_query_capability(
            &AiToolId::parse(call.tool_id()).expect("admitted capability ID should parse"),
            call.tool_fingerprint(),
            call.arguments().clone(),
        )
        .expect("admitted generated plan should compile");
    assert!(
        compiled
            .descriptor()
            .document
            .contains("children(page: $v1) { edges { node { id label } } }")
    );
    let result = ProviderDynamicToolResult::new(&call, json!({"ok": true}))
        .expect("compiled generated result should validate");
    actor
        .dynamic_tool_response(request_id, &result)
        .expect("exact generated responder path should encode");
}

#[test]
fn generated_query_retained_create_and_resume_keep_the_frozen_definition_set() {
    let (_, _, definition, _) = generated_relational_query_surface();
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![definition.clone()],
            ..model_request()
        },
        &AiCodexAppServerBootstrapInstructions::disabled(),
    )
    .expect("frozen generated input should validate");
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, input.tools());
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-1", 3);
    actor
        .accept(&turn_completed_notification(&thread_id, "turn-generated-1"))
        .expect("first generated turn should complete");

    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", &thread_id)
        .expect("generated cursor should validate");
    actor
        .resume_thread(&cursor, &input)
        .expect("unchanged frozen generated definitions should resume");
    actor
        .accept(br#"{"id":4,"result":{"thread":{"id":"thread-generated-1"}}}"#)
        .expect("resume response should bind");
    actor
        .accept(&thread_started_notification(&thread_id))
        .expect("resume notification should bind");
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-generated-2", 5);

    let mut changed = definition;
    changed.description = "Changed after binding.".to_owned();
    let changed_input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        ModelRequest {
            instructions: Vec::new(),
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: vec![changed],
            ..model_request()
        },
        &AiCodexAppServerBootstrapInstructions::disabled(),
    )
    .expect("changed generated definition remains structurally valid");
    actor
        .accept(&turn_completed_notification(&thread_id, "turn-generated-2"))
        .expect("second generated turn should complete");
    assert!(matches!(
        actor.resume_thread(&cursor, &changed_input),
        Err(ProviderError::Rejected)
    ));
    actor
        .resume_thread(&cursor, &input)
        .expect("exact frozen generated definitions should remain resumable");
}

#[test]
fn codex_projection_rejects_malformed_required_and_unrepresentable_generated_shapes() {
    let (_compiled, catalog, definition, plan) = generated_relational_query_surface();
    let catalog_id = AiToolId::parse(&definition.tool_id).expect("capability ID should parse");
    assert!(matches!(
        catalog.compile_query_capability(&catalog_id, "stale-fingerprint", plan.clone()),
        Err(crate::AiError::Forbidden)
    ));

    let mutation = generated_automatic_mutation_definition();
    let mutation_id = AiToolId::parse(&mutation.tool_id).expect("mutation ID should parse");
    assert!(matches!(
        catalog.query_capability_model_definition(&mutation_id, "create_parent"),
        Err(crate::AiError::Forbidden)
    ));
    assert!(matches!(
        catalog.compile_query_capability(&mutation_id, &mutation.fingerprint, plan),
        Err(crate::AiError::Forbidden)
    ));

    let subscription = generated_subscription_definition();
    assert!(
        serde_json::to_string(&subscription.parameters)
            .expect("subscription schema should encode")
            .contains("oneOf")
    );
    assert!(matches!(
        project_codex_dynamic_tools(std::slice::from_ref(&subscription)),
        Err(ProviderError::Rejected)
    ));

    for required in [
        json!("fields"),
        json!({"fields": true}),
        json!([1]),
        json!(["fields", "fields"]),
        json!(["unknown"]),
    ] {
        let mut malformed = definition.clone();
        malformed.parameters = closed_object_schema(Some(required));
        malformed
            .parameters
            .as_object_mut()
            .expect("schema")
            .insert(
                "properties".to_owned(),
                json!({
                    "fields": {
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }
                }),
            );
        assert!(
            matches!(
                project_codex_dynamic_tools(std::slice::from_ref(&malformed)),
                Err(ProviderError::Rejected)
            ),
            "malformed required must remain rejected"
        );
    }

    let mut unknown_keyword = definition.clone();
    unknown_keyword.parameters = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "fields": { "$ref": "#/definitions/fields" }
        },
        "required": ["fields"],
        "additionalProperties": false
    });
    assert!(matches!(
        project_codex_dynamic_tools(std::slice::from_ref(&unknown_keyword)),
        Err(ProviderError::Rejected)
    ));

    let mut unbounded = definition.clone();
    unbounded.parameters = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "fields": {
                "type": "object",
                "properties": {},
                "additionalProperties": true
            }
        },
        "required": [],
        "additionalProperties": false
    });
    assert!(matches!(
        project_codex_dynamic_tools(std::slice::from_ref(&unbounded)),
        Err(ProviderError::Rejected)
    ));

    let omitted = ModelToolDefinition {
        tool_id: "closed.optional".to_owned(),
        provider_name: "closed_optional".to_owned(),
        fingerprint: "b".repeat(64),
        description: "Closed optional object.".to_owned(),
        parameters: closed_object_schema(None),
        strict: true,
        defer_loading: false,
    };
    let explicit_empty = ModelToolDefinition {
        parameters: closed_object_schema(Some(json!([]))),
        ..omitted.clone()
    };
    let omitted_projection = project_codex_dynamic_tools(std::slice::from_ref(&omitted))
        .expect("omitted required is the empty set");
    let explicit_projection = project_codex_dynamic_tools(std::slice::from_ref(&explicit_empty))
        .expect("explicit empty required remains admitted");
    assert_eq!(
        omitted_projection.protocol_values[0]["inputSchema"],
        explicit_projection.protocol_values[0]["inputSchema"]
    );
    assert_eq!(
        omitted_projection.protocol_values[0].pointer("/inputSchema/required"),
        Some(&json!([]))
    );
    assert_eq!(
        omitted_projection.protocol_values[0].pointer("/inputSchema/properties/optional/required"),
        Some(&json!([]))
    );
    assert_ne!(
        omitted_projection.fingerprints,
        explicit_projection.fingerprints
    );
}

#[test]
fn dynamic_tools_only_profile_requires_direct_model_and_closes_native_surfaces() {
    for mode in [
        AiCodexAppServerModelToolMode::CodeMode,
        AiCodexAppServerModelToolMode::CodeModeOnly,
    ] {
        assert!(matches!(
            AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(mode),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }
    let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
        AiCodexAppServerModelToolMode::Direct,
    )
    .expect("direct-tool profile should validate");
    assert!(profile.supports_experimental_dynamic_tools());
    assert!(profile.requires_isolated_configuration_home());
    let arguments = profile.codex_arguments();
    assert_eq!(
        &arguments[..3],
        ["app-server", "--stdio", "--strict-config"]
    );
    assert!(!arguments.contains(&"--enable"));
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        if *feature == CODE_MODE_HOST_FEATURE {
            assert!(
                !arguments
                    .windows(2)
                    .any(|pair| pair == ["--disable", *feature]),
                "Codex 0.148.0 requires the process-level {feature} gate for direct dynamicToolCall delivery"
            );
            continue;
        }
        assert!(
            arguments
                .windows(2)
                .any(|pair| pair == ["--disable", *feature]),
            "missing disabled feature {feature}"
        );
    }

    let web_profile = profile.with_web_search(true);
    let web_arguments = web_profile.codex_arguments();
    assert!(web_profile.web_search_enabled());
    assert!(
        !web_arguments
            .windows(2)
            .any(|pair| pair == ["--disable", "standalone_web_search"])
    );
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        if matches!(*feature, CODE_MODE_HOST_FEATURE | "standalone_web_search") {
            continue;
        }
        assert!(
            web_arguments
                .windows(2)
                .any(|pair| pair == ["--disable", *feature]),
            "web search must not widen native feature {feature}"
        );
    }
}

#[test]
fn provider_advertises_only_implemented_retained_local_capabilities() {
    let counters = Arc::new(Counters::new());
    let provider = AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters, 1, 2));
    let capabilities = provider.capabilities();
    assert!(capabilities.streaming);
    assert!(capabilities.local);
    assert!(capabilities.provider_retained_continuation);
    assert!(!capabilities.custom_tools);
    assert!(!capabilities.stateless_continuation);
    assert!(!capabilities.web_search);
    assert!(!capabilities.code_execution);

    let web_provider = AiCodexAppServerProvider::new(
        web_search_registration("1.0.0"),
        pool(Arc::new(Counters::new()), 1, 2),
    );
    assert!(web_provider.capabilities().web_search);

    let dynamic_provider = AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        pool(Arc::new(Counters::new()), 1, 2),
    );
    assert!(dynamic_provider.capabilities().custom_tools);
    assert!(
        dynamic_provider
            .capabilities()
            .provider_retained_continuation
    );

    let unverified_dynamic_provider = AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        AiCodexAppServerRunPool::new(
            Arc::new(TextOnlyFactory),
            AiCodexAppServerRunLimits::default(),
        ),
    );
    assert!(!unverified_dynamic_provider.capabilities().custom_tools);
}

#[test]
fn native_approved_outcome_continues_as_new_json_input_without_duplicate_callback() {
    let value = json!({"formatVersion":1,"kind":"FrameworkApprovedToolOutcome","toolCallId":uuid::Uuid::new_v4(),"providerCallId":"consumed-call","toolId":"records.update","state":"completed","output":{"changed":true}});
    let mut request = dynamic_model_request();
    request.continuation = Some(crate::ModelContinuation::ProviderResponse {
        response_id: "settled-turn".to_owned(),
    });
    request.input = vec![ModelInputBlock::Json {
        value: value.clone(),
    }];
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(request.clone()).unwrap();
    assert_eq!(input.input(), &[value.to_string()]);
    request.input = vec![ModelInputBlock::ToolResult {
        call_id: "consumed-call".to_owned(),
        tool_id: "records.update".to_owned(),
        output: json!({"changed":true}),
    }];
    assert!(AiCodexAppServerTurnInput::try_from_dynamic_request(request.clone()).is_err());
    request.input = vec![ModelInputBlock::Json {
        value: json!({"kind":"FrameworkApprovedToolOutcome","output":{"changed":true}}),
    }];
    assert!(AiCodexAppServerTurnInput::try_from_dynamic_request(request).is_err());
}
