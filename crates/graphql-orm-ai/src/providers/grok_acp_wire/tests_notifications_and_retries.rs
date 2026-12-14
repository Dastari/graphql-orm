//! Unit tests for notifications, tool lifecycle, stationarity, retries, cancellation, and reloads.

use std::sync::Arc;

use futures::StreamExt;
use serde_json::json;

use super::notifications::ToolNotifications;
use super::process::{
    AiGrokAcpWireProcess, FIXED_TITLE, STATIONARITY_EXPLANATION, classify_protocol, rejected,
};
use super::tests_support::{
    NoTools, fixture, new_session_reads, response, retry_update, retrying, update, usage,
};
use crate::providers::grok_acp_provider::AiGrokAcpRunProcess;
use crate::{AiProviderFailureCategory as Failure, ProviderError, ProviderEvent};

#[test]
fn rejected_notifications_report_closed_reasons_without_provider_content() {
    let cases = [
        (
            "session/update",
            json!({"sessionUpdate":"tool_call", "toolCallId":"tool-1", "_meta":{"x.ai/tool":{"name":"unoffered-sensitive-name", "namespace":"grok_build"}}}),
            Failure::ProtocolNativeTool,
        ),
        (
            "session/update",
            json!({"sessionUpdate":"tool_call_update", "toolCallId":"unknown-sensitive-id"}),
            Failure::ProtocolToolLifecycle,
        ),
        (
            "session/update",
            json!({"sessionUpdate":"sensitive-unknown-tool"}),
            Failure::ProtocolUnknownNotification,
        ),
        (
            "_x.ai/session_notification",
            json!({"sessionUpdate":"compaction_started"}),
            Failure::ProtocolSideInference,
        ),
        (
            "_x.ai/session_notification",
            json!({"sessionUpdate":"background_tasks", "tasks":[{"id":"sensitive-task"}]}),
            Failure::ProtocolBackgroundActivity,
        ),
        (
            "_x.ai/session_notification",
            json!({"sessionUpdate":"session_summary_generated", "session_summary":"sensitive-title"}),
            Failure::ProtocolSideInference,
        ),
    ];
    for (method, update, expected) in cases {
        let frame = json!({"jsonrpc":"2.0", "method":method, "params":{"sessionId":"session-1", "update":update}});
        let error = AiGrokAcpWireProcess::notification(
            &frame,
            Some("session-1"),
            false,
            &mut ToolNotifications::default(),
        )
        .unwrap_err();
        assert_eq!(error.safe_category(), expected);
        assert!(!format!("{error:?} {error}").contains("sensitive"));
    }
    let mismatch = json!({"method":"session/update", "params":{"sessionId":"other", "update":{"sessionUpdate":"agent_message_chunk", "content":{"type":"text", "text":"sensitive"}}}});
    assert_eq!(
        AiGrokAcpWireProcess::notification(
            &mismatch,
            Some("session-1"),
            false,
            &mut ToolNotifications::default()
        )
        .unwrap_err()
        .safe_category(),
        Failure::ProtocolSessionMismatch
    );
    assert_eq!(
        classify_protocol(ProviderError::Unavailable, Failure::ProtocolSdk).safe_category(),
        Failure::TransportUnavailable
    );
    assert_eq!(
        classify_protocol(rejected(), Failure::ProtocolSdk).safe_category(),
        Failure::ProtocolSdk
    );
}

#[test]
fn unknown_display_tool_must_fail_without_execution_before_completion() {
    let frame = |update| json!({"jsonrpc":"2.0", "method":"session/update", "params":{"sessionId":"session-1", "update":update}});
    let start = frame(
        json!({"sessionUpdate":"tool_call", "toolCallId":"unknown-1", "kind":"other", "status":"pending", "title":"unavailable-name", "rawInput":{"private":"never-executed"}}),
    );
    for status in ["in_progress", "completed", "pending"] {
        let mut state = ToolNotifications::default();
        AiGrokAcpWireProcess::notification(&start, Some("session-1"), false, &mut state).unwrap();
        assert!(!state.awaiting_rejection.is_empty());
        let update = frame(
            json!({"sessionUpdate":"tool_call_update", "toolCallId":"unknown-1", "status":status}),
        );
        assert_eq!(
            AiGrokAcpWireProcess::notification(&update, Some("session-1"), false, &mut state)
                .unwrap_err()
                .safe_category(),
            Failure::ProtocolNativeTool
        );
    }
    let mut state = ToolNotifications::default();
    AiGrokAcpWireProcess::notification(&start, Some("session-1"), false, &mut state).unwrap();
    let failed = frame(
        json!({"sessionUpdate":"tool_call_update", "toolCallId":"unknown-1", "status":"failed"}),
    );
    AiGrokAcpWireProcess::notification(&failed, Some("session-1"), false, &mut state).unwrap();
    assert!(state.awaiting_rejection.is_empty());
    // A terminal rejection cannot later become successful or be replayed.
    assert!(
        AiGrokAcpWireProcess::notification(&failed, Some("session-1"), false, &mut state).is_err()
    );
    assert!(
        AiGrokAcpWireProcess::notification(&start, Some("session-1"), false, &mut state).is_err()
    );
}

#[tokio::test]
async fn frame_and_reload_limits_keep_distinct_content_free_failures() {
    let (process, _) = fixture(vec![response(1, json!({}))]);
    let mut state = process.state.lock().await;
    state.frames = 65_536;
    let error = AiGrokAcpWireProcess::read(process.transport.as_ref(), &mut state)
        .await
        .unwrap_err();
    assert_eq!(error.safe_category(), Failure::ProtocolFrameLimit);
    let reload = json!({"jsonrpc":"2.0", "id":"skills-reload", "result":{"result":{"reloaded":0}}});
    for _ in 0..16 {
        assert!(AiGrokAcpWireProcess::internal_reload(&reload, &mut state).unwrap());
    }
    assert_eq!(
        AiGrokAcpWireProcess::internal_reload(&reload, &mut state)
            .unwrap_err()
            .safe_category(),
        Failure::ProtocolInternalReload
    );
}

#[tokio::test]
async fn stationary_end_turn_explains_partial_work_only_with_complete_usage() {
    for valid_usage in [true, false] {
        let mut terminal =
            json!({"stopReason":"end_turn","_meta":{"cancellationCategory":"action_stationarity"}});
        if valid_usage {
            terminal["_meta"]["usage"] = usage();
        }
        let mut reads = new_session_reads();
        reads.push(response(9, terminal));
        let (process, wire) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let events: Vec<_> = process
            .prompt(vec!["synthetic".into()], Arc::new(NoTools))
            .await
            .unwrap()
            .collect()
            .await;
        if valid_usage {
            assert_eq!(events.len(), 4);
            assert!(matches!(events[2], Ok(ProviderEvent::Usage { .. })));
            assert!(
                matches!(&events[1], Ok(ProviderEvent::TextDelta{text}) if text == STATIONARITY_EXPLANATION)
            );
            assert!(matches!(
                events[3],
                Ok(ProviderEvent::ResponseCompleted { .. })
            ));
        } else {
            assert!(events.last().unwrap().is_err());
            assert!(!events.iter().any(|event| matches!(
                event,
                Ok(ProviderEvent::TextDelta { .. } | ProviderEvent::ResponseCompleted { .. })
            )));
        }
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
async fn stationarity_does_not_turn_cancellation_unknown_categories_or_bad_usage_into_success() {
    for (stop, category, completion, broken_usage) in [
        ("cancelled", "action_stationarity", false, false),
        ("end_turn", "unknown-sensitive-category", false, false),
        ("end_turn", "action_stationarity", true, false),
        ("end_turn", "action_stationarity", false, true),
    ] {
        let mut terminal =
            json!({"stopReason":stop,"_meta":{"cancellationCategory":category,"usage":usage()}});
        if completion {
            terminal["_meta"]["completionKind"] = json!("removedFromQueue");
        }
        if broken_usage {
            terminal["_meta"]["usage"]["totalTokens"] = json!(0);
        }
        let mut reads = new_session_reads();
        reads.push(response(9, terminal));
        let (process, _) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let events: Vec<_> = process
            .prompt(vec!["synthetic".into()], Arc::new(NoTools))
            .await
            .unwrap()
            .collect()
            .await;
        assert!(events.last().unwrap().is_err());
        assert!(!events.iter().any(|event| matches!(
            event,
            Ok(ProviderEvent::TextDelta { .. } | ProviderEvent::ResponseCompleted { .. })
        )));
        assert!(!format!("{:?}", events.last().unwrap()).contains("sensitive"));
    }
}

#[tokio::test]
async fn transient_retry_status_keeps_one_prompt_and_requires_metered_completion() {
    for metered in [true, false] {
        let mut reads = new_session_reads();
        reads.extend([
            retrying(1),
            retrying(2),
            update("agent_message_chunk", "recovered"),
        ]);
        let terminal = if metered {
            json!({"stopReason":"end_turn","_meta":{"usage":usage()}})
        } else {
            json!({"stopReason":"end_turn"})
        };
        reads.push(response(9, terminal));
        let (process, wire) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let events: Vec<_> = process
            .prompt(vec!["synthetic".into()], Arc::new(NoTools))
            .await
            .unwrap()
            .collect()
            .await;
        assert!(matches!(
            events[0],
            Ok(ProviderEvent::ResponseStarted { .. })
        ));
        assert!(matches!(&events[1], Ok(ProviderEvent::TextDelta { text }) if text == "recovered"));
        if metered {
            assert_eq!(events.len(), 4);
            assert!(matches!(
                events[2],
                Ok(ProviderEvent::Usage {
                    input_tokens: 100,
                    ..
                })
            ));
            assert!(matches!(
                events[3],
                Ok(ProviderEvent::ResponseCompleted { .. })
            ));
        } else {
            assert_eq!(events.len(), 3);
            assert!(events[2].is_err());
        }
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

#[test]
fn retry_status_is_session_bound_bounded_and_never_accepts_control_requests() {
    let valid = retrying(1);
    let mut rejected_frames = Vec::new();
    for (pointer, value) in [
        ("/params/sessionId", json!("another-session")),
        ("/id", json!(123)),
        ("/params/update/attempt", json!(0)),
        ("/params/update/attempt", json!(4)),
        ("/params/update/attempt", json!(-1)),
        ("/params/update/max_retries", json!(1025)),
        ("/params/update/type", json!("auto_recovery_started")),
        ("/params/update/reason", json!({"sensitive":"value"})),
        ("/params/update/error_type", json!({"sensitive":"value"})),
    ] {
        let mut frame = valid.clone();
        if pointer == "/id" {
            frame["id"] = value;
        } else {
            *frame.pointer_mut(pointer).unwrap() = value;
        }
        rejected_frames.push(frame);
    }
    for frame in rejected_frames {
        assert!(
            AiGrokAcpWireProcess::retry_notification(&frame, "session-1", &mut 0, 1024).is_err()
        );
    }
    let mut count = 0;
    for _ in 0..3 {
        AiGrokAcpWireProcess::retry_notification(&valid, "session-1", &mut count, 3).unwrap();
    }
    assert!(AiGrokAcpWireProcess::retry_notification(&valid, "session-1", &mut count, 3).is_err());
    assert!(
        AiGrokAcpWireProcess::notification(&valid, None, true, &mut ToolNotifications::default())
            .is_err(),
        "retry status cannot activate work during initialization or resume"
    );
}

#[tokio::test]
async fn exhausted_and_failed_retries_never_complete_or_expose_provider_text() {
    for (status, expected) in [
        (
            json!({"type":"exhausted","attempts":3,"reason":"synthetic secret"}),
            crate::AiProviderFailureCategory::TransportUnavailable,
        ),
        (
            json!({"type":"exhausted","attempts":3,"reason":"synthetic secret","is_rate_limited":true}),
            crate::AiProviderFailureCategory::RateLimit,
        ),
        (
            json!({"type":"failed","error_type":"auth","message":"synthetic secret"}),
            crate::AiProviderFailureCategory::ProviderRejection,
        ),
    ] {
        let mut reads = new_session_reads();
        reads.extend([
            retrying(1),
            retry_update(status),
            response(
                9,
                json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
            ),
        ]);
        let (process, wire) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let events: Vec<_> = process
            .prompt(vec!["synthetic".into()], Arc::new(NoTools))
            .await
            .unwrap()
            .collect()
            .await;
        assert_eq!(events.len(), 2);
        let error = events[1].as_ref().unwrap_err();
        assert_eq!(error.safe_category(), expected);
        assert!(!error.to_string().contains("synthetic secret"));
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
async fn cancellation_after_native_retry_does_not_resubmit_the_prompt() {
    let mut reads = new_session_reads();
    reads.extend([retrying(1), response(9, json!({"stopReason":"cancelled"}))]);
    let (process, wire) = fixture(reads);
    process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(vec!["synthetic".into()], Arc::new(NoTools))
        .await
        .unwrap();
    stream.next().await.unwrap().unwrap();
    process.cancel().await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap(),
        Err(ProviderError::Cancelled)
    ));
    assert!(stream.next().await.is_none());
    let writes = wire.writes.lock().unwrap();
    assert_eq!(
        writes
            .iter()
            .filter(|frame| frame["method"] == "session/prompt")
            .count(),
        1
    );
    assert_eq!(writes.last().unwrap()["method"], "session/cancel");
}

#[tokio::test]
async fn cancellation_without_usage_never_completes_or_invents_zero() {
    let mut reads = new_session_reads();
    reads.push(response(9, json!({"stopReason":"cancelled"})));
    let (process, wire) = fixture(reads);
    process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(vec!["synthetic".into()], Arc::new(NoTools))
        .await
        .unwrap();
    process.cancel().await.unwrap();
    stream.next().await.unwrap().unwrap();
    assert!(matches!(
        stream.next().await.unwrap(),
        Err(ProviderError::Cancelled)
    ));
    assert!(stream.next().await.is_none());
    assert_eq!(
        wire.writes.lock().unwrap().last().unwrap()["method"],
        "session/cancel"
    );
}

#[test]
fn native_tools_background_work_and_compaction_fail_closed() {
    for value in [
        json!({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"tool_call","toolCallId":"a","title":"shell"}}}),
        json!({"jsonrpc":"2.0","method":"_x.ai/session_notification","params":{"update":{"sessionUpdate":"background_tasks","tasks":[{"id":"a"}]}}}),
        json!({"jsonrpc":"2.0","method":"_x.ai/session_notification","params":{"update":{"sessionUpdate":"compaction_started"}}}),
    ] {
        assert!(
            AiGrokAcpWireProcess::notification(
                &value,
                None,
                false,
                &mut ToolNotifications::default()
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn unavailable_display_tool_allows_correction_but_not_unresolved_completion() {
    for resolved in [false, true] {
        let mut reads = new_session_reads();
        reads.push(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"sessionUpdate":"tool_call","toolCallId":"unavailable","kind":"other","status":"pending"}}}));
        if resolved {
            reads.push(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"sessionUpdate":"tool_call_update","toolCallId":"unavailable","status":"failed"}}}));
        }
        reads.push(response(
            9,
            json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
        ));
        let (process, transport) = fixture(reads);
        process.create_empty_session().await.unwrap();
        let mut stream = process
            .prompt(vec!["synthetic".into()], Arc::new(NoTools))
            .await
            .unwrap();
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            ProviderEvent::ResponseStarted { .. }
        ));
        if resolved {
            assert!(matches!(
                stream.next().await.unwrap().unwrap(),
                ProviderEvent::Usage { .. }
            ));
            assert!(matches!(
                stream.next().await.unwrap().unwrap(),
                ProviderEvent::ResponseCompleted { .. }
            ));
        } else {
            assert_eq!(
                stream.next().await.unwrap().unwrap_err().safe_category(),
                Failure::ProtocolToolLifecycle
            );
        }
        assert!(stream.next().await.is_none());
        assert_eq!(
            transport
                .writes
                .lock()
                .unwrap()
                .iter()
                .filter(|v| v["method"] == "session/prompt")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn workflows_reload_during_prompt_does_not_terminate_or_replay_the_turn() {
    let mut reads = new_session_reads();
    reads.push(json!({"jsonrpc":"2.0","id":"workflows-reload","result":{"result":{"reloaded":1}}}));
    reads.push(response(
        9,
        json!({"stopReason":"end_turn","_meta":{"usage":usage()}}),
    ));
    let (process, transport) = fixture(reads);
    process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(vec!["synthetic".into()], Arc::new(NoTools))
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::ResponseStarted { .. }
    ));
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::Usage { .. }
    ));
    assert!(matches!(
        stream.next().await.unwrap().unwrap(),
        ProviderEvent::ResponseCompleted { .. }
    ));
    assert!(stream.next().await.is_none());
    let writes = transport.writes.lock().unwrap();
    assert_eq!(
        writes
            .iter()
            .filter(|v| v["method"] == "session/prompt")
            .count(),
        1
    );
}

#[tokio::test]
async fn only_exact_internal_reload_and_manual_fixed_title_are_accepted() {
    let (process, _) = fixture(vec![]);
    let mut state = process.state.lock().await;
    assert!(
        AiGrokAcpWireProcess::internal_reload(
            &json!({"jsonrpc":"2.0","id":"skills-reload","result":{"result":{"reloaded":1}}}),
            &mut state
        )
        .unwrap()
    );
    assert!(
        AiGrokAcpWireProcess::internal_reload(
            &json!({"jsonrpc":"2.0","id":"skills-reload","result":{"result":{"reloaded":2}}}),
            &mut state
        )
        .is_err()
    );
    assert!(
        AiGrokAcpWireProcess::internal_reload(
            &json!({"jsonrpc":"2.0","id":"workflows-reload","result":{"result":{"reloaded":1}}}),
            &mut state
        )
        .unwrap()
    );
    assert!(
        !AiGrokAcpWireProcess::internal_reload(
            &json!({"jsonrpc":"2.0","id":"other-reload","result":{"result":{"reloaded":1}}}),
            &mut state
        )
        .unwrap()
    );
    assert!(
        AiGrokAcpWireProcess::internal_reload(
            &json!({"jsonrpc":"2.0","id":"workflows-reload","result":{"result":{"reloaded":1,"changedCommands":["x"]}}}),
            &mut state
        )
        .is_err()
    );
    let mut manual = json!({"jsonrpc":"2.0","method":"_x.ai/session_notification","params":{"sessionId":"session-1","update":{"sessionUpdate":"session_summary_generated","session_summary":FIXED_TITLE},"_meta":{"x.ai/titleIsManual":true}}});
    assert!(
        AiGrokAcpWireProcess::notification(
            &manual,
            Some("session-1"),
            true,
            &mut ToolNotifications::default()
        )
        .is_ok()
    );
    manual["params"]["_meta"]["x.ai/titleIsManual"] = json!(false);
    assert!(
        AiGrokAcpWireProcess::notification(
            &manual,
            Some("session-1"),
            true,
            &mut ToolNotifications::default()
        )
        .is_err()
    );
}
