//! 3-tier tolerance regression suite for Claude Code stream-json wire protocol.

use std::sync::Arc;

use futures::StreamExt;
use serde_json::{Value, json};

use super::tests_support::{
    GOLDEN_MODEL, ScriptedTransport, golden_assistant_text, golden_init_response,
    golden_registration, golden_result_success, golden_system_init, golden_user_replay_for_plain,
};
use crate::providers::claude_code_provider::AiClaudeCodeRunProcess;
use crate::providers::claude_code_wire::AiClaudeCodeWireProcess;
use crate::providers::harness_tolerance::MAXIMUM_UNKNOWN_NOTIFICATIONS;
use crate::{AiProviderFailureCategory as Failure, ProviderEvent};

async fn run_turn_with_extra_frames(extra: Vec<Value>) -> Result<Vec<ProviderEvent>, Failure> {
    let registration = Arc::new(golden_registration("claude-tol", vec![], false));
    let mut frames = vec![
        golden_init_response("init-1"),
        golden_system_init(&registration),
        golden_user_replay_for_plain("hi"),
    ];
    frames.extend(extra);
    frames.push(golden_assistant_text(
        "msg_tol",
        GOLDEN_MODEL,
        "done",
        10,
        20,
        5,
        8,
    ));
    frames.push(golden_result_success(GOLDEN_MODEL, 10, 20, 5, 8, 1));
    let transport = Arc::new(ScriptedTransport::new(frames));
    let process = AiClaudeCodeWireProcess::new(registration, transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => events.push(event),
            Err(error) => return Err(error.safe_category()),
        }
    }
    Ok(events)
}

#[tokio::test]
async fn drops_informational_unknown_field_and_up_to_256_unknown_notifications_fails_on_257th() {
    // 1. Unknown informational field on system/init, assistant, and result is dropped.
    let registration = Arc::new(golden_registration("claude-tol-fields", vec![], false));
    let mut sys_init = golden_system_init(&registration);
    sys_init["displayBannerLabel"] = json!("beta-ui");
    let mut assistant = golden_assistant_text("msg_1", GOLDEN_MODEL, "ok", 10, 20, 5, 8);
    assistant["message"]["uiHint"] = json!("compact");
    let mut result = golden_result_success(GOLDEN_MODEL, 10, 20, 5, 8, 1);
    result["renderLatencyMs"] = json!(4);
    let transport = Arc::new(ScriptedTransport::new(vec![
        golden_init_response("init-1"),
        sys_init,
        golden_user_replay_for_plain("hi"),
        assistant,
        result,
    ]));
    let process = AiClaudeCodeWireProcess::new(registration, transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
    let mut completed = false;
    while let Some(item) = stream.next().await {
        if matches!(item.unwrap(), ProviderEvent::ResponseCompleted { .. }) {
            completed = true;
        }
    }
    assert!(completed);

    // 2. Exactly 256 small informational unknown notifications succeed.
    let ok_batch: Vec<Value> = (0..MAXIMUM_UNKNOWN_NOTIFICATIONS)
        .map(|i| json!({"type": "ui_progress_hint", "percent": i}))
        .collect();
    assert!(run_turn_with_extra_frames(ok_batch).await.is_ok());

    // 3. The 257th unknown notification fails closed.
    let over_batch: Vec<Value> = (0..=MAXIMUM_UNKNOWN_NOTIFICATIONS)
        .map(|i| json!({"type": "ui_progress_hint", "percent": i}))
        .collect();
    assert_eq!(
        run_turn_with_extra_frames(over_batch).await.unwrap_err(),
        Failure::ProtocolUnknownNotification
    );
}

#[tokio::test]
async fn refuses_all_tier1_requests_and_forbidden_protocol_events() {
    // Unknown control_request
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "control_request",
        "request_id": "req-unknown",
        "request": {"subtype": "elicitation", "prompt": "confirm"}
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolViolation);

    // can_use_tool control_request
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "control_request",
        "request_id": "req-perm",
        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "id"}}
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolViolation);

    // hook_callback control_request
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "control_request",
        "request_id": "req-hook",
        "request": {"subtype": "hook_callback", "callback_id": "cb-1"}
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolViolation);

    // hook_* system event
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "system",
        "subtype": "hook_started",
        "hook_name": "pre_tool"
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolViolation);

    // compact_boundary system event
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "system",
        "subtype": "compact_boundary",
        "compact_metadata": {"trigger": "auto"}
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolSideInference);

    // Non-broker tool_use inside assistant message
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "assistant",
        "parent_tool_use_id": null,
        "message": {
            "id": "msg_native_tool",
            "role": "assistant",
            "model": GOLDEN_MODEL,
            "content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {}}]
        }
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolNativeTool);

    // Unknown content block type inside assistant message
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "assistant",
        "parent_tool_use_id": null,
        "message": {
            "id": "msg_unknown_block",
            "role": "assistant",
            "model": GOLDEN_MODEL,
            "content": [{"type": "server_tool_use", "id": "srv_1"}]
        }
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolViolation);

    // Unknown stop_reason on assistant message
    let err = run_turn_with_extra_frames(vec![json!({
        "type": "assistant",
        "parent_tool_use_id": null,
        "message": {
            "id": "msg_bad_stop",
            "role": "assistant",
            "model": GOLDEN_MODEL,
            "stop_reason": "refusal_unknown_v9",
            "content": [{"type": "text", "text": "x"}]
        }
    })])
    .await
    .unwrap_err();
    assert_eq!(err, Failure::ProtocolResponse);
}

#[tokio::test]
async fn refuses_unknown_result_subtype_unknown_token_counter_and_foreign_model_usage() {
    let registration = Arc::new(golden_registration("claude-tol-result", vec![], false));

    // 1. Unknown result.subtype
    let mut bad_subtype = golden_result_success(GOLDEN_MODEL, 10, 0, 0, 5, 1);
    bad_subtype["subtype"] = json!("partial_unknown_v2");
    let transport = Arc::new(ScriptedTransport::new(vec![
        golden_init_response("init-1"),
        golden_system_init(&registration),
        golden_user_replay_for_plain("hi"),
        golden_assistant_text("msg_1", GOLDEN_MODEL, "x", 10, 0, 0, 5),
        bad_subtype,
    ]));
    let process = AiClaudeCodeWireProcess::new(registration.clone(), transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
    let mut err = None;
    while let Some(item) = stream.next().await {
        if let Err(e) = item {
            err = Some(e);
            break;
        }
    }
    assert_eq!(err.unwrap().safe_category(), Failure::ProtocolResponse);

    // 2. Unknown token counter in result.usage
    let mut bad_tokens = golden_result_success(GOLDEN_MODEL, 10, 0, 0, 5, 1);
    bad_tokens["usage"]["thinking_output_tokens"] = json!(99);
    let transport = Arc::new(ScriptedTransport::new(vec![
        golden_init_response("init-1"),
        golden_system_init(&registration),
        golden_user_replay_for_plain("hi"),
        golden_assistant_text("msg_1", GOLDEN_MODEL, "x", 10, 0, 0, 5),
        bad_tokens,
    ]));
    let process = AiClaudeCodeWireProcess::new(registration.clone(), transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
    let mut err = None;
    while let Some(item) = stream.next().await {
        if let Err(e) = item {
            err = Some(e);
            break;
        }
    }
    assert_eq!(err.unwrap().safe_category(), Failure::UsageInvalid);

    // 3. Foreign model in result.modelUsage
    let mut foreign_model = golden_result_success(GOLDEN_MODEL, 10, 0, 0, 5, 1);
    foreign_model["modelUsage"]["claude-haiku-4-5"] = json!({
        "inputTokens": 5,
        "outputTokens": 5,
        "cacheReadInputTokens": 0,
        "cacheCreationInputTokens": 0
    });
    let transport = Arc::new(ScriptedTransport::new(vec![
        golden_init_response("init-1"),
        golden_system_init(&registration),
        golden_user_replay_for_plain("hi"),
        golden_assistant_text("msg_1", GOLDEN_MODEL, "x", 10, 0, 0, 5),
        foreign_model,
    ]));
    let process = AiClaudeCodeWireProcess::new(registration, transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
    let mut err = None;
    while let Some(item) = stream.next().await {
        if let Err(e) = item {
            err = Some(e);
            break;
        }
    }
    assert_eq!(err.unwrap().safe_category(), Failure::ProtocolModelMismatch);
}
