//! Unit tests for session lifecycle, approval control replies, profile freezing, and usage handling.

use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};

use super::process::SERVER;
use super::tests_support::{
    NoTools, config, fixture, initialization, new_session_reads, response, update, usage,
};
use crate::providers::grok_acp_provider::AiGrokAcpRunProcess;
use crate::{
    AiProviderFailureCategory as Failure, AiProviderSessionCursor, ProviderDynamicToolResponder,
    ProviderError, ProviderEvent,
};

struct ControlReplies(std::sync::atomic::AtomicUsize);

#[async_trait]
impl ProviderDynamicToolResponder for ControlReplies {
    async fn respond(
        &self,
        call: crate::ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        let index = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let kind = match index {
            0 => crate::AiNativeToolControlKind::ApprovalPending,
            1 => crate::AiNativeToolControlKind::ConsequentialCallsPaused,
            _ => panic!("a no-effect receipt must not replay a callback"),
        };
        crate::ProviderDynamicToolResult::new(&call, kind.model_value())
    }
}

fn native_control_reads(terminal: Value) -> Vec<Value> {
    let mut reads = new_session_reads();
    let sdk = |id, method, params| {
        json!({"jsonrpc":"2.0","id":id,
        "method":"_x.ai/mcp/sdk_call","params":{"serverId":SERVER,"message":{
            "jsonrpc":"2.0","id":id,"method":method,"params":params}}})
    };
    reads.push(sdk(
        100,
        "initialize",
        json!({"protocolVersion":"2025-11-25"}),
    ));
    reads.push(sdk(101, "tools/list", json!({})));
    for id in [102, 103] {
        reads.push(sdk(
            id,
            "tools/call",
            json!({"name":"discover","arguments":{}}),
        ));
    }
    reads.push(update("agent_message_chunk", "Awaiting approval."));
    reads.push(terminal);
    reads
}

// These are transport fixtures, not a substitute for the coordinator's persisted
// candidate/egress/finalized-approval proofs. Use its actual closed reply value.
#[tokio::test]
async fn native_approval_control_wire_replies_require_usage_and_never_retry() {
    for successful in [true, false] {
        let terminal = if successful {
            response(
                9,
                json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
            )
        } else {
            response(9, json!({"stopReason":"end_turn"}))
        };
        let (process, wire) = fixture(native_control_reads(terminal));
        process.create_empty_session().await.unwrap();
        let responder = Arc::new(ControlReplies(std::sync::atomic::AtomicUsize::new(0)));
        let mut stream = process
            .prompt(vec!["synthetic request".into()], responder.clone())
            .await
            .unwrap();
        let mut completed = 0;
        let mut settled_usage = 0;
        let mut calls = 0;
        let mut failed = false;
        while let Some(event) = stream.next().await {
            match event {
                Ok(ProviderEvent::ToolCallCompleted { .. }) => calls += 1,
                Ok(ProviderEvent::Usage { .. }) => settled_usage += 1,
                Ok(ProviderEvent::ResponseCompleted { .. }) => completed += 1,
                Err(_) => failed = true,
                _ => {}
            }
        }
        assert_eq!(calls, 2);
        assert_eq!(responder.0.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(completed, usize::from(successful));
        assert_eq!(settled_usage, usize::from(successful));
        assert_eq!(failed, !successful);
        let writes = wire.writes.lock().unwrap();
        assert_eq!(
            writes
                .iter()
                .filter(|v| v["method"] == "session/prompt")
                .count(),
            1
        );
        for (id, kind) in [
            (102, crate::AiNativeToolControlKind::ApprovalPending),
            (
                103,
                crate::AiNativeToolControlKind::ConsequentialCallsPaused,
            ),
        ] {
            let replies: Vec<_> = writes.iter().filter(|v| v["id"] == id).collect();
            assert_eq!(replies.len(), 1);
            let reply = replies[0];
            assert_eq!(reply["result"]["result"]["isError"], false);
            let body: Value = serde_json::from_str(
                reply["result"]["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(body, kind.model_value());
        }
    }
}

#[tokio::test]
async fn native_approval_control_wire_fresh_session_after_uncertain_turn_is_isolated() {
    let (old, old_wire) = fixture(native_control_reads(response(
        9,
        json!({"stopReason":"end_turn"}),
    )));
    let cursor = old.create_empty_session().await.unwrap();
    let mut stream = old
        .prompt(
            vec!["synthetic request".into()],
            Arc::new(ControlReplies(std::sync::atomic::AtomicUsize::new(0))),
        )
        .await
        .unwrap();
    let mut failed = false;
    while let Some(event) = stream.next().await {
        failed |= event.is_err();
    }
    assert!(failed);
    drop(stream);
    old_wire
        .reads
        .lock()
        .unwrap()
        .push_back(response(10, json!({"success":true})));
    old.delete_session(&cursor).await.unwrap();
    let writes_before = old_wire.writes.lock().unwrap().len();

    let (fresh, fresh_wire) = fixture(native_control_reads(response(
        9,
        json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
    )));
    fresh.create_empty_session().await.unwrap();
    let mut fresh_stream = fresh
        .prompt(
            vec!["new synthetic request".into()],
            Arc::new(ControlReplies(std::sync::atomic::AtomicUsize::new(0))),
        )
        .await
        .unwrap();
    let mut completed = 0;
    while let Some(event) = fresh_stream.next().await {
        if matches!(event.unwrap(), ProviderEvent::ResponseCompleted { .. }) {
            completed += 1;
        }
    }
    assert_eq!(completed, 1);
    assert_eq!(old_wire.writes.lock().unwrap().len(), writes_before);
    let fresh_writes = fresh_wire.writes.lock().unwrap();
    assert_eq!(
        fresh_writes
            .iter()
            .filter(|v| v["method"] == "session/new")
            .count(),
        1
    );
    assert_eq!(
        fresh_writes
            .iter()
            .filter(|v| v["method"] == "session/prompt")
            .count(),
        1
    );
}

#[tokio::test]
async fn provider_max_turns_is_execution_limit_after_prompt_dispatch() {
    for metered in [false, true] {
        let mut terminal =
            json!({"stopReason":"cancelled", "_meta":{"cancellationCategory":"max_turns_reached"}});
        if metered {
            terminal["_meta"]["usage"] = usage();
        }
        let mut reads = new_session_reads();
        reads.push(response(9, terminal));
        let (process, wire) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let mut stream = process
            .prompt(vec!["synthetic request".into()], Arc::new(NoTools))
            .await
            .unwrap();
        let mut failures = 0;
        while let Some(event) = stream.next().await {
            match event {
                Err(error) => {
                    assert_eq!(error.safe_category(), Failure::ExecutionLimit);
                    failures += 1;
                }
                Ok(ProviderEvent::ResponseCompleted { .. }) => {
                    panic!("limit is not completion")
                }
                _ => {}
            }
        }
        assert_eq!(failures, 1);
        assert_eq!(
            wire.writes
                .lock()
                .unwrap()
                .iter()
                .filter(|frame| frame["method"] == "session/prompt")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn frozen_profile_scalar_selection_stream_and_usage() {
    let mut reads = new_session_reads();
    reads.extend([
        update("agent_thought_chunk", "private reasoning"),
        update("agent_message_chunk", "hello"),
        response(
            9,
            json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
        ),
    ]);
    let (process, wire) = fixture(reads);
    process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(
            vec!["/context\n@/synthetic/canary".into()],
            Arc::new(NoTools),
        )
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::ResponseStarted { .. }
    ));
    assert!(
        matches!(stream.next().await.unwrap().unwrap(), ProviderEvent::TextDelta { text } if text == "hello")
    );
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::Usage {
            input_tokens: 100,
            output_tokens: 20,
            cached_input_tokens: 10
        }
    ));
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::ResponseCompleted { .. }
    ));
    assert!(stream.next().await.is_none());
    let writes = wire.writes.lock().unwrap();
    assert_eq!(writes[1]["params"]["methodId"], "cached_token");
    assert_eq!(
        writes[2]["params"]["_meta"]["agentProfile"]["injectDefaultTools"],
        false
    );
    assert_eq!(
        writes[2]["params"]["_meta"]["agentProfile"]["toolConfig"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        writes[2]["params"]["_meta"]["agentProfile"]["disallowedTools"],
        json!(["Agent", "web_search", "x_search"])
    );
    assert_eq!(writes[3]["params"]["value"], "grok-4.7");
    assert_eq!(writes[4]["params"]["value"], "low");
    let sent = writes
        .iter()
        .find(|frame| frame["method"] == "session/prompt")
        .unwrap();
    let block = &sent["params"]["prompt"][0];
    assert_eq!(block.as_object().unwrap().len(), 2);
    assert!(block.get("_meta").is_none());
    let literal = block["text"].as_str().unwrap();
    assert!(!literal.trim_start().starts_with('/') && !literal.contains('@'));
    assert_eq!(
        serde_json::from_str::<String>(literal.split_once('\n').unwrap().1).unwrap(),
        "/context\n@/synthetic/canary"
    );
}

#[tokio::test]
async fn restart_resume_discards_history_and_delete_requires_authoritative_success() {
    let mut reads = initialization();
    reads.extend([
        update("agent_message_chunk", "completed earlier"),
        response(3, config()),
        response(4, json!({"success":true})),
        response(5, json!({"success":false})),
    ]);
    let (process, wire) = fixture(reads);
    let cursor =
        AiProviderSessionCursor::new(process.registration.cursor_kind(), "session-1").unwrap();
    process.resume_session(&cursor).await.unwrap();
    process.delete_session(&cursor).await.unwrap();
    assert!(process.delete_session(&cursor).await.is_err());
    assert_eq!(wire.writes.lock().unwrap()[2]["method"], "session/resume");
}

#[tokio::test]
async fn moved_retained_namespace_rejects_resume_and_delete_before_transport() {
    let (process, wire) = fixture(vec![]);
    let moved = process
        .registration
        .as_ref()
        .clone()
        .with_retained_namespace("e".repeat(64))
        .unwrap();
    let cursor = AiProviderSessionCursor::new(moved.cursor_kind(), "session-1").unwrap();
    assert!(process.resume_session(&cursor).await.is_err());
    assert!(process.delete_session(&cursor).await.is_err());
    assert!(wire.writes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_usage_wrong_correlation_and_resume_callback_fail_closed() {
    for terminal in [
        response(9, json!({"stopReason":"end_turn"})),
        response(
            99,
            json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
        ),
    ] {
        let mut reads = new_session_reads();
        reads.push(terminal);
        let (process, _) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let mut stream = process
            .prompt(vec!["synthetic".into()], Arc::new(NoTools))
            .await
            .unwrap();
        stream.next().await.unwrap().unwrap();
        assert!(stream.next().await.unwrap().is_err());
    }
    let mut reads = initialization();
    reads.push(json!({"jsonrpc":"2.0","id":100,"method":"session/request_permission","params":{}}));
    let (process, _) = fixture(reads);
    let cursor =
        AiProviderSessionCursor::new(process.registration.cursor_kind(), "session-1").unwrap();
    assert!(process.resume_session(&cursor).await.is_err());
}

#[tokio::test]
async fn complete_usage_above_reservation_estimate_is_retained() {
    let mut actual = usage();
    actual["inputTokens"] = json!(29390);
    actual["outputTokens"] = json!(3000);
    actual["totalTokens"] = json!(32390);
    actual["modelUsage"]["grok-4.7-build"]["inputTokens"] = json!(29390);
    actual["modelUsage"]["grok-4.7-build"]["outputTokens"] = json!(3000);
    actual["modelUsage"]["grok-4.7-build"]["totalTokens"] = json!(32390);
    let mut reads = new_session_reads();
    reads.push(response(
        9,
        json!({"stopReason":"end_turn","_meta":{"usage":actual}}),
    ));
    let (process, _) = fixture(reads);
    process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(vec!["synthetic".into()], Arc::new(NoTools))
        .await
        .unwrap();
    stream.next().await.unwrap().unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::Usage {
            input_tokens: 29390,
            output_tokens: 3000,
            ..
        }
    ));
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::ResponseCompleted { .. }
    ));
}
