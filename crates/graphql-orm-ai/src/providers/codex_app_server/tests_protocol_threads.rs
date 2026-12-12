//! Thread creation, resume, effort and bootstrap protocol tests.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::tests::{
    bootstrap_instructions, dynamic_model_request, dynamic_registration, dynamic_tool,
    initialized_protocol_actor, thread_started_notification, thread_status_notification,
    trusted_bootstrap, turn, turn_completed_notification, turn_started_notification,
};
use super::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, AiCodexAppServerBootstrapInstructions,
    AiCodexAppServerLaunchProfile, AiCodexAppServerModelToolMode, AiCodexAppServerRegistration,
    AiCodexAppServerTurnInput,
};
use crate::{ModelReasoningEffort, ProviderError};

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
fn retained_actor_repeats_response_first_create_resume_and_turn_lifecycle() {
    let mut actor = initialized_protocol_actor();
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &trusted_bootstrap(),
            &[],
        )
        .expect("persistent create should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("create response should bind");
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("create notification should complete the lifecycle");

    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");
    actor
        .resume_thread(&cursor, &turn())
        .expect("the same actor should begin a new resume lifecycle");
    assert!(!actor.retained_resume_ready(&cursor));
    actor
        .accept(br#"{"id":3,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should belong to the new lifecycle");
    assert!(!actor.retained_resume_ready(&cursor));
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("resume notification should complete the new lifecycle");
    assert!(actor.retained_resume_ready(&cursor));
    actor
        .start_turn("thread-retained-1", &turn())
        .expect("turn should start only after both resume observations");
}

#[test]
fn retained_actor_repeats_notification_first_create_and_resume_lifecycle() {
    let mut actor = initialized_protocol_actor();
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &trusted_bootstrap(),
            &[],
        )
        .expect("persistent create should encode");
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("create notification may arrive first");
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");
    assert!(matches!(
        actor.resume_thread(&cursor, &turn()),
        Err(ProviderError::Rejected)
    ));
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("create response should complete the lifecycle");

    actor
        .resume_thread(&cursor, &turn())
        .expect("resume should begin a fresh observation phase");
    assert!(!actor.retained_resume_ready(&cursor));
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("resume notification may arrive first");
    assert!(!actor.retained_resume_ready(&cursor));
    actor
        .accept(br#"{"id":3,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should complete the lifecycle");
    assert!(actor.retained_resume_ready(&cursor));
    actor
        .start_turn("thread-retained-1", &turn())
        .expect("turn should start after notification-first correlation");
}

#[test]
fn retained_actor_completes_three_consecutive_turns_on_one_cursor() {
    let mut actor = initialized_protocol_actor();
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &trusted_bootstrap(),
            &[],
        )
        .expect("persistent create should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("create response should bind");
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("create notification should complete the lifecycle");
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");

    for cycle in 0_u64..3 {
        actor
            .resume_thread(&cursor, &turn())
            .expect("each terminal turn should admit another exact resume");
        assert!(!actor.retained_resume_ready(&cursor));
        let resume_id = 3 + cycle * 2;
        let resume_response =
            format!(r#"{{"id":{resume_id},"result":{{"thread":{{"id":"thread-retained-1"}}}}}}"#);
        if cycle % 2 == 0 {
            actor
                .accept(resume_response.as_bytes())
                .expect("response-first resume should bind");
            assert!(!actor.retained_resume_ready(&cursor));
            actor
                .accept(&thread_started_notification("thread-retained-1"))
                .expect("response-first notification should complete resume");
        } else {
            actor
                .accept(&thread_started_notification("thread-retained-1"))
                .expect("notification-first resume should bind");
            assert!(!actor.retained_resume_ready(&cursor));
            actor
                .accept(resume_response.as_bytes())
                .expect("notification-first response should complete resume");
        }
        assert!(actor.retained_resume_ready(&cursor));

        actor
            .start_turn("thread-retained-1", &turn())
            .expect("ready retained lifecycle should admit a turn");
        let turn_id = format!("turn-retained-{cycle}");
        let turn_response_id = resume_id + 1;
        let turn_response =
            format!(r#"{{"id":{turn_response_id},"result":{{"turn":{{"id":"{turn_id}"}}}}}}"#);
        actor
            .accept(turn_response.as_bytes())
            .expect("turn response should bind");
        actor
            .accept(&turn_started_notification("thread-retained-1", &turn_id))
            .expect("turn notification should bind");
        actor
            .accept(&turn_completed_notification("thread-retained-1", &turn_id))
            .expect("tool-free terminal turn should complete");
    }
}

#[test]
fn retained_actor_requires_each_lifecycle_pair_and_preserves_dynamic_definitions() {
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic input should validate");
    let mut actor = initialized_protocol_actor();
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &AiCodexAppServerBootstrapInstructions::disabled(),
            input.tools(),
        )
        .expect("persistent dynamic create should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("create response should bind");

    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");
    assert!(matches!(
        actor.resume_thread(&cursor, &input),
        Err(ProviderError::Rejected)
    ));
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("missing create notification should complete the lifecycle");
    actor
        .resume_thread(&cursor, &input)
        .expect("complete create lifecycle should permit exact resume");
    actor
        .accept(br#"{"id":3,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should bind");
    assert!(matches!(
        actor.resume_thread(&cursor, &input),
        Err(ProviderError::Rejected)
    ));
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("resume notification should complete the lifecycle");

    actor
        .start_turn("thread-retained-1", &input)
        .expect("first retained turn should encode");
    actor
        .accept(br#"{"id":4,"result":{"turn":{"id":"turn-retained-1"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&turn_started_notification(
            "thread-retained-1",
            "turn-retained-1",
        ))
        .expect("turn notification should bind");
    actor
        .accept(&turn_completed_notification(
            "thread-retained-1",
            "turn-retained-1",
        ))
        .expect("tool-free terminal turn should complete");

    let mut changed_request = dynamic_model_request();
    changed_request.tools[0].description = "Changed after binding.".to_owned();
    let changed_input = AiCodexAppServerTurnInput::try_from_dynamic_request(changed_request)
        .expect("changed definition remains structurally valid");
    assert!(matches!(
        actor.resume_thread(&cursor, &changed_input),
        Err(ProviderError::Rejected)
    ));
    actor
        .resume_thread(&cursor, &input)
        .expect("second exact resume should begin after terminal turn");
    actor
        .accept(br#"{"id":5,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("second resume response should bind");
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("second resume notification should bind");
    assert!(matches!(
        actor.start_turn("thread-retained-1", &changed_input),
        Err(ProviderError::InvalidRequest)
    ));
    actor
        .start_turn("thread-retained-1", &input)
        .expect("frozen definitions should remain usable");
}

#[test]
fn retained_thread_protocol_creates_empty_resumes_exact_and_deletes_exact_cursor() {
    let mut empty_guard = initialized_protocol_actor();
    let create = String::from_utf8(
        empty_guard
            .start_persistent_empty_thread(
                "codex-test-model",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                &[],
            )
            .expect("empty retained thread should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(create.contains("\"method\":\"thread/start\""));
    assert!(create.contains("\"ephemeral\":false"));
    assert!(create.contains("\"developerInstructions\":null"));
    assert!(create.contains("\"approvalPolicy\":\"never\""));
    assert!(create.contains("\"sandbox\":\"read-only\""));
    assert!(!create.contains("dynamicTools"));
    assert!(!create.contains("turn/start"));
    empty_guard
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-empty"}}}"#)
        .expect("persistent create response should bind");
    empty_guard
        .accept(&thread_started_notification("thread-retained-empty"))
        .expect("persistent create notification should bind");
    let empty_cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-empty")
            .expect("empty cursor should validate");
    empty_guard
        .delete_thread(&empty_cursor)
        .expect("persistent readiness thread should delete");
    assert!(matches!(
        empty_guard.accept(&thread_status_notification(
            "thread-retained-empty",
            json!({"type": "notLoaded"}),
        )),
        Err(ProviderError::Rejected)
    ));
    empty_guard
        .accept(br#"{"id":3,"result":{}}"#)
        .expect("persistent delete response should bind");
    assert!(matches!(
        empty_guard.accept(&thread_status_notification(
            "thread-retained-empty",
            json!({"type": "notLoaded"}),
        )),
        Err(ProviderError::Rejected)
    ));

    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic request should convert");
    let mut dynamic_create = initialized_protocol_actor();
    let create = String::from_utf8(
        dynamic_create
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &AiCodexAppServerBootstrapInstructions::disabled(),
                input.tools(),
            )
            .expect("empty dynamic retained thread should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(create.contains("\"dynamicTools\""));
    assert!(create.contains("\"inventory_count\""));
    assert!(!create.contains("turn/start"));
    dynamic_create
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("persistent dynamic create response should bind");
    dynamic_create
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("persistent dynamic create notification should bind");
    let direct = String::from_utf8(
        dynamic_create
            .start_turn("thread-retained-1", &input)
            .expect("newly bound persistent thread should start directly"),
    )
    .expect("direct turn frame should be UTF-8");
    assert!(direct.contains("\"method\":\"turn/start\""));
    assert!(!direct.contains("thread/resume"));

    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");
    let mut swapped_request = dynamic_model_request();
    swapped_request.model = "other-model".to_owned();
    let swapped_input = AiCodexAppServerTurnInput::try_from_dynamic_request(swapped_request)
        .expect("bounded swapped request should convert");
    assert!(matches!(
        dynamic_create.resume_thread(&cursor, &swapped_input),
        Err(ProviderError::Rejected)
    ));

    let mut guard = initialized_protocol_actor();
    let resume = String::from_utf8(
        guard
            .resume_thread(&cursor, &input)
            .expect("exact retained thread should resume"),
    )
    .expect("frame should be UTF-8");
    assert!(resume.contains("\"method\":\"thread/resume\""));
    assert!(resume.contains("\"threadId\":\"thread-retained-1\""));
    assert!(resume.contains("\"model\":\"model-1\""));
    assert!(resume.contains("\"approvalPolicy\":\"never\""));
    assert!(resume.contains("\"sandbox\":\"read-only\""));
    assert!(!resume.contains("dynamicTools"));
    assert!(!resume.contains("\"input\""));
    guard
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should bind");
    guard
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("resume notification should bind");

    let delete = String::from_utf8(
        guard
            .delete_thread(&cursor)
            .expect("exact retained thread should delete"),
    )
    .expect("frame should be UTF-8");
    assert!(delete.contains("\"method\":\"thread/delete\""));
    assert!(delete.contains("\"threadId\":\"thread-retained-1\""));
    guard
        .accept(br#"{"id":3,"result":{}}"#)
        .expect("delete response should bind");
    assert!(matches!(
        guard.accept(&thread_status_notification(
            "thread-retained-1",
            json!({"type": "notLoaded"}),
        )),
        Err(ProviderError::Rejected)
    ));

    let swapped = crate::AiProviderSessionCursor::new("other.thread", "thread-retained-1")
        .expect("bounded swapped cursor should construct");
    assert!(matches!(
        guard.resume_thread(&swapped, &input),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        guard.delete_thread(&swapped),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn changed_static_offering_has_real_fresh_thread_wire_and_no_retained_definition_override() {
    let semantic = dynamic_model_request();
    let original = AiCodexAppServerTurnInput::try_from_dynamic_request(semantic.clone()).unwrap();
    let mut with_image = semantic;
    let mut image_tool = with_image.tools[0].clone();
    image_tool.tool_id = "preview.image".into();
    image_tool.provider_name = "preview_image".into();
    image_tool.fingerprint = hex::encode(Sha256::digest(b"fixture-original-bound-image-tool"));
    with_image.tools.push(image_tool);
    let expanded = AiCodexAppServerTurnInput::try_from_dynamic_request(with_image).unwrap();
    let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
    let mut old = initialized_protocol_actor();
    let initial: Value = serde_json::from_slice(
        &old.start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &bootstrap,
            original.tools(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(initial["method"], "thread/start");
    assert_eq!(
        initial["params"]["dynamicTools"].as_array().unwrap().len(),
        1
    );
    assert!(initial["params"].get("input").is_none());
    old.accept(br#"{"id":2,"result":{"thread":{"id":"offering-original"}}}"#)
        .unwrap();
    old.accept(&thread_started_notification("offering-original"))
        .unwrap();
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "offering-original")
            .unwrap();
    assert!(
        old.resume_thread(&cursor, &expanded).is_err(),
        "retained definitions cannot be replaced in Rust alone"
    );
    let delete: Value = serde_json::from_slice(&old.delete_thread(&cursor).unwrap()).unwrap();
    assert_eq!(delete["method"], "thread/delete");
    assert_eq!(delete["params"]["threadId"], "offering-original");
    assert!(
        old.start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &bootstrap,
            expanded.tools()
        )
        .is_err(),
        "pending deletion does not admit another thread"
    );
    old.accept(br#"{"id":3,"result":{}}"#).unwrap();
    let mut fresh = initialized_protocol_actor();
    let replacement: Value = serde_json::from_slice(
        &fresh
            .start_persistent_empty_thread(
                "model-1",
                ModelReasoningEffort::Unspecified,
                &bootstrap,
                expanded.tools(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replacement["method"], "thread/start");
    let names = replacement["params"]["dynamicTools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["inventory_count", "preview_image"]);
    assert!(replacement["params"].get("input").is_none());
    assert!(replacement["params"].get("threadId").is_none());
    assert_eq!(replacement["params"]["model"], initial["params"]["model"]);
}
