//! Golden NDJSON transcript tests, init attestation failure tests, partial
//! streaming delta tests, error subtype tests, and input-envelope escaping.

use std::sync::Arc;

use futures::StreamExt;
use serde_json::{Value, json};

use super::tests_support::{
    FakeClaudeTransport, GOLDEN_MODEL, ScriptedTransport, golden_assistant_text,
    golden_init_response, golden_rate_limit_event, golden_registration, golden_result_success,
    golden_system_init, golden_tool, golden_user_replay,
};
use crate::providers::claude_code_provider::AiClaudeCodeRunProcess;
use crate::providers::claude_code_wire::AiClaudeCodeWireProcess;
use crate::{AiProviderFailureCategory as Failure, ProviderEvent};

#[tokio::test]
async fn golden_text_turn_with_rate_limit_thinking_dropped_and_input_escaped() {
    let registration = Arc::new(golden_registration("claude-text", vec![], false));
    let transport = Arc::new(FakeClaudeTransport::new(
        registration.clone(),
        false,
        false,
        1,
    ));
    let process = AiClaudeCodeWireProcess::new(registration, transport.clone()).unwrap();

    assert!(!process.dispatch_started());
    assert!(!process.accepted_by_provider());
    process.initialize().await.unwrap();
    assert!(!process.dispatch_started());

    // Slash command and @file reference must be wrapped in reversible JSON-string envelope.
    let mut stream = process
        .prompt(vec!["/compact @/etc/passwd hello".to_owned()], None)
        .await
        .unwrap();
    assert!(process.dispatch_started());

    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("text turn should succeed"));
    }
    assert!(process.accepted_by_provider());

    // Raw thinking block MUST NOT be emitted as ReasoningSummaryDelta.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::ReasoningSummaryDelta { .. }))
    );
    assert!(matches!(
        events.first(),
        Some(ProviderEvent::ResponseStarted {
            response_id: Some(_)
        })
    ));
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::TextDelta { text } if text == "Hello from Claude Code harness."
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::Usage {
            input_tokens: 425,
            output_tokens: 40,
            cached_input_tokens: 250,
        }
    )));
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted {
            response_id: Some(_)
        })
    ));

    // Verify usage details stored for D3(a) channel.
    let usage = process.take_turn_usage().expect("usage should be stored");
    assert_eq!(usage.input_tokens, 425);
    assert_eq!(usage.cached_input_tokens, 250);
    assert_eq!(usage.cache_write_input_tokens, 75);
    assert_eq!(usage.reasoning_output_tokens, 0);

    // Verify input envelope escaped `@` and avoided leading `/`.
    let written = transport.written_frames().await;
    let user_frame = written.iter().find(|v| v["type"] == "user").unwrap();
    let wire_text = user_frame["message"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(wire_text.starts_with("Message content as a JSON string"));
    assert!(!wire_text.contains('@'));
    assert!(wire_text.contains("\\u0040/etc/passwd"));
}

#[tokio::test]
async fn golden_partial_streaming_emits_deltas_without_duplicating_final_assistant_text() {
    let registration = Arc::new(golden_registration("claude-stream", vec![], true));
    let mut frames = vec![
        golden_init_response("init-1"),
        golden_system_init(&registration),
        golden_user_replay("replayed"),
        golden_rate_limit_event(),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "message_start",
                "message": {"id": "msg_stream_1", "model": GOLDEN_MODEL}
            }
        }),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "thinking", "thinking": ""}
            }
        }),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "thinking_delta", "thinking": "secret thought"}
            }
        }),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_start",
                "index": 1,
                "content_block": {"type": "text", "text": ""}
            }
        }),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 1,
                "delta": {"type": "text_delta", "text": "Hello "}
            }
        }),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "index": 1,
                "delta": {"type": "text_delta", "text": "world!"}
            }
        }),
        json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
            "event": {
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn"}
            }
        }),
        golden_assistant_text(
            "msg_stream_1",
            GOLDEN_MODEL,
            "Hello world!",
            50,
            100,
            25,
            10,
        ),
        golden_result_success(GOLDEN_MODEL, 50, 100, 25, 10, 1),
    ];
    let transport = Arc::new(ScriptedTransport::new(std::mem::take(&mut frames)));
    let process = AiClaudeCodeWireProcess::new(registration, transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();

    let mut texts = Vec::new();
    while let Some(item) = stream.next().await {
        match item.unwrap() {
            ProviderEvent::TextDelta { text } => texts.push(text),
            ProviderEvent::ReasoningSummaryDelta { .. } => {
                panic!("raw thinking must never become ReasoningSummaryDelta");
            }
            _ => {}
        }
    }
    assert_eq!(texts, vec!["Hello ", "world!"]);
}

#[tokio::test]
async fn init_attestation_failures_reject_pre_and_post_dispatch_correctly() {
    let registration = Arc::new(golden_registration(
        "claude-attest",
        vec![golden_tool()],
        false,
    ));

    type InitMutator = (&'static str, fn(&mut Value));
    let mutate_cases: &[InitMutator] = &[
        ("extra native tool", |v| {
            v["tools"].as_array_mut().unwrap().push(json!("Bash"));
        }),
        ("extra MCP server", |v| {
            v["mcp_servers"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name": "rogue", "status": "connected"}));
        }),
        ("disconnected broker server", |v| {
            v["mcp_servers"][0]["status"] = json!("failed");
        }),
        ("model drift", |v| {
            v["model"] = json!("claude-haiku-4-5");
        }),
        ("permissionMode drift", |v| {
            v["permissionMode"] = json!("bypassPermissions");
        }),
        ("apiKeySource mismatch", |v| {
            v["apiKeySource"] = json!("env");
        }),
        ("non-empty plugins", |v| {
            v["plugins"] = json!(["third-party-plugin"]);
        }),
        ("non-empty agents", |v| {
            v["agents"] = json!(["custom-reviewer"]);
        }),
        ("non-empty skills", |v| {
            v["skills"] = json!(["deploy"]);
        }),
        ("non-empty slash_commands", |v| {
            v["slash_commands"] = json!(["/compact"]);
        }),
    ];

    // 1. Pre-dispatch: system/init arriving during initialize fails before dispatch_started.
    for (label, mutate) in mutate_cases {
        let mut init_frame = golden_system_init(&registration);
        mutate(&mut init_frame);
        let transport = Arc::new(ScriptedTransport::new(vec![
            init_frame,
            golden_init_response("init-1"),
        ]));
        let process = AiClaudeCodeWireProcess::new(registration.clone(), transport).unwrap();
        let err = process
            .initialize()
            .await
            .expect_err(&format!("pre-dispatch {label} must fail"));
        assert!(
            !process.dispatch_started(),
            "{label} must stay pre-dispatch"
        );
        assert_ne!(err.safe_category(), Failure::Timeout);
    }

    // 2. Post-dispatch: system/init arriving after user frame fails after dispatch_started.
    let text_reg = Arc::new(golden_registration("claude-attest-post", vec![], false));
    for (label, mutate) in mutate_cases {
        if *label == "disconnected broker server" {
            continue;
        }
        let mut init_frame = golden_system_init(&text_reg);
        mutate(&mut init_frame);
        let transport = Arc::new(ScriptedTransport::new(vec![
            golden_init_response("init-1"),
            init_frame,
            golden_user_replay("hi"),
        ]));
        let process = AiClaudeCodeWireProcess::new(text_reg.clone(), transport).unwrap();
        process.initialize().await.unwrap();
        let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
        assert!(process.dispatch_started(), "{label} is post-dispatch");
        let err = stream
            .next()
            .await
            .expect("stream should yield error")
            .expect_err(&format!("post-dispatch {label} must fail"));
        assert_ne!(err.safe_category(), Failure::Timeout);
    }
}

#[tokio::test]
async fn result_error_subtypes_and_missing_result_fail_closed_without_zero_usage() {
    let registration = Arc::new(golden_registration("claude-errors", vec![], false));

    let error_cases = [
        ("error_max_turns", true, Failure::ExecutionLimit),
        ("error_max_budget_usd", true, Failure::ExecutionLimit),
        ("error_during_execution", true, Failure::ProviderRejection),
        (
            "error_max_structured_output_retries",
            true,
            Failure::ProtocolResponse,
        ),
        ("success", true, Failure::ProviderRejection),
    ];

    for (subtype, is_error, expected) in error_cases {
        let transport = Arc::new(ScriptedTransport::new(vec![
            golden_init_response("init-1"),
            golden_system_init(&registration),
            golden_user_replay("hi"),
            golden_assistant_text("msg_1", GOLDEN_MODEL, "partial", 10, 0, 0, 5),
            json!({
                "type": "result",
                "subtype": subtype,
                "is_error": is_error,
                "num_turns": 1
            }),
        ]));
        let process = AiClaudeCodeWireProcess::new(registration.clone(), transport).unwrap();
        process.initialize().await.unwrap();
        let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
        let mut saw_usage = false;
        let mut saw_err = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(ProviderEvent::Usage { .. }) => saw_usage = true,
                Ok(_) => {}
                Err(error) => {
                    saw_err = Some(error);
                    break;
                }
            }
        }
        assert!(!saw_usage, "{subtype} must never fabricate usage");
        assert_eq!(
            saw_err.expect("must fail").safe_category(),
            expected,
            "subtype {subtype}"
        );
    }

    // Missing result (EOF mid-stream) fails closed without emitting zero usage.
    let transport = Arc::new(ScriptedTransport::new(vec![
        golden_init_response("init-1"),
        golden_system_init(&registration),
        golden_user_replay("hi"),
        golden_assistant_text("msg_1", GOLDEN_MODEL, "cut off", 10, 0, 0, 5),
    ]));
    let process = AiClaudeCodeWireProcess::new(registration, transport).unwrap();
    process.initialize().await.unwrap();
    let mut stream = process.prompt(vec!["hi".to_owned()], None).await.unwrap();
    let mut saw_usage = false;
    let mut terminal_err = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(ProviderEvent::Usage { .. }) => saw_usage = true,
            Ok(_) => {}
            Err(error) => {
                terminal_err = Some(error);
                break;
            }
        }
    }
    assert!(!saw_usage);
    assert_eq!(
        terminal_err
            .expect("EOF without result must fail")
            .safe_category(),
        Failure::ProcessExit
    );
}
