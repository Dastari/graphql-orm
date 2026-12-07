use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::constants::*;
use super::protocol_actor::*;
use super::protocol_wire::*;
use super::registration::*;
use super::tests_support::*;
use super::turn_input::*;
use crate::{
    AiProviderDispatchOutcome, AiProviderFailureCategory, ModelReasoningEffort,
    ProviderDynamicToolResult, ProviderError, ProviderEvent, ProviderEventStream,
};

#[test]
fn ignored_read_state_positive_baseline() {
    let frame = lifecycle_notification(
        "thread/readState/changed",
        json!({
            "threadId": "thread-1", "readState": {"revision": "r1", "firstUnread": null}
        }),
    );
    let mut strict = active_protocol_actor();
    assert!(strict.accept(&frame).is_err());
    let mut tolerant = active_protocol_actor().with_ignored_read_state_notifications();
    assert!(tolerant.accept(&frame).is_ok());
    tolerant
        .accept(&token_usage_notification("thread-1", "turn-1"))
        .unwrap();
    tolerant
        .accept(&turn_completed_notification("thread-1", "turn-1"))
        .unwrap();
}

fn read_marker(params: Value) -> Vec<u8> {
    lifecycle_notification("thread/readState/changed", params)
}

fn valid_read_marker() -> Value {
    json!({"threadId":"thread-1", "readState":{"revision":"r1", "firstUnread":null}})
}

#[test]
fn ignored_read_state_preserves_all_protocol_state_and_between_turns() {
    let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
    for position in [
        Value::Null,
        json!({"type":"threadStart"}),
        json!({"type":"turn","turnId":"previous-turn"}),
    ] {
        let before = format!("{actor:?}");
        let mut params = valid_read_marker();
        params["readState"]["firstUnread"] = position;
        assert_eq!(
            actor.accept(&read_marker(params)).unwrap(),
            AiCodexAppServerInbound::IgnoredNotification
        );
        let mut expected = before;
        let count = actor.ignored_notification_count();
        expected = expected.replace(
            &format!("ignored_notification_count: {}", count - 1),
            &format!("ignored_notification_count: {count}"),
        );
        assert_eq!(format!("{actor:?}"), expected);
    }
    actor
        .accept(&token_usage_notification("thread-1", "turn-1"))
        .unwrap();
    actor
        .accept(&turn_completed_notification("thread-1", "turn-1"))
        .unwrap();
    assert!(actor.active_turn_id.is_none());
    assert_eq!(
        actor.accept(&read_marker(valid_read_marker())).unwrap(),
        AiCodexAppServerInbound::IgnoredNotification
    );
    assert!(actor.active_turn_id.is_none());
}

#[test]
fn ignored_read_state_flood_is_lifetime_bounded() {
    let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
    let frame = read_marker(valid_read_marker());
    for _ in 0..32 {
        assert_eq!(
            actor.accept(&frame).unwrap(),
            AiCodexAppServerInbound::IgnoredNotification
        );
    }
    for _ in 0..1000 {
        assert!(actor.accept(&frame).is_err());
    }
    assert_eq!(actor.ignored_notification_count(), 32);
    actor
        .accept(&token_usage_notification("thread-1", "turn-1"))
        .unwrap();
    actor
        .accept(&turn_completed_notification("thread-1", "turn-1"))
        .unwrap();
    assert!(actor.accept(&frame).is_err());
}

#[test]
fn ignored_read_state_refuses_unproven_payloads_and_methods() {
    let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
    for params in [
        json!({}),
        json!({"threadId":"other", "readState":{"revision":"r1"}}),
        json!({"threadId":"thread-1", "readState":{"revision":""}}),
        json!({"threadId":"thread-1", "readState":{"revision":1}}),
        json!({"threadId":"thread-1", "readState":{"revision":"r1","effectExecuted":true}}),
        json!({"threadId":"thread-1", "readState":{"revision":"r1","firstUnread":{"type":"toolCall"}}}),
        json!({"threadId":"thread-1", "readState":{"revision":"r1","firstUnread":{"type":"turn","turnId":"x","usage":1}}}),
        json!({"threadId":"thread-1", "readState":{"revision":"r1"},"approval":true}),
        json!({"threadId":"thread-1", "readState":{"revision":"r1"},"tokenUsage":{}}),
        json!({"threadId":"thread-1", "readState":{"revision":"r1"},"turn":{"status":"completed"}}),
    ] {
        assert!(actor.accept(&read_marker(params)).is_err());
    }
    for method in [
        "item/futureTool",
        "turn/futureOutcome",
        "thread/tokenUsage/future",
        "approval/future",
        "account/rateLimits/updated",
        "turn/moderationMetadata",
        "thread/readState/future",
        "thread/readState/changed\nforged",
        &"x".repeat(10000),
    ] {
        assert!(
            actor
                .accept(&lifecycle_notification(method, valid_read_marker()))
                .is_err()
        );
    }
    for frame in [
        json!({"id":99,"method":"thread/readState/changed","params":valid_read_marker()}),
        json!({"method":"thread/readState/changed","params":valid_read_marker(),"extra":true}),
        json!({"method":"thread/readState/changed","params":null}),
    ] {
        assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
    }
    assert!(actor.accept(b"{").is_err());
    for frame in [
        br#"{"method":"thread/readState/changed","params":{"threadId":"thread-1","readState":{"revision":"r1","firstUnread":{"type":"threadStart","effectExecuted":true}}}}"#.as_slice(),
        br#"{"method":"thread/readState/changed","params":{"threadId":"other","threadId":"thread-1","readState":{"revision":"r1"}}}"#.as_slice(),
        br#"{"method":"thread/readState/changed","params":{"threadId":"thread-1","readState":{"revision":"r1","revision":"r2"}}}"#.as_slice(),
        br#"{"method":"thread/readState/changed","emittedAtMs":0,"params":{"threadId":"thread-1","readState":{"revision":"r1"}}}"#.as_slice(),
    ] { assert!(actor.accept(frame).is_err()); }
    let unknown_item = lifecycle_notification(
        "item/started",
        json!({"threadId":"thread-1","turnId":"turn-1","item":{"id":"unknown-item","type":"futureTool"}}),
    );
    assert!(actor.accept(&unknown_item).is_err());
    let frame = read_marker(valid_read_marker());
    let mut padded = vec![b' '; 8 * 1024];
    padded.extend_from_slice(&frame);
    assert!(actor.accept(&padded).is_err());
    actor.maximum_frame_bytes = frame.len() - 1;
    assert!(actor.accept(&frame).is_err());
    assert_eq!(actor.ignored_notification_count(), 0);
}

#[test]
fn ignored_read_state_cannot_replace_outstanding_effect_or_outcome() {
    let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
    actor
        .started_dynamic_calls
        .insert("call-1".into(), "tool-1".into());
    actor.accept(&read_marker(valid_read_marker())).unwrap();
    assert_eq!(actor.started_dynamic_calls.len(), 1);
    assert!(
        actor
            .accept(&turn_completed_notification("thread-1", "turn-1"))
            .is_err()
    );
    assert!(matches!(
        codex_dispatch_outcome(Err(ProviderError::Rejected)),
        AiProviderDispatchOutcome::FailedAfterPossibleDispatch(_)
    ));
}

#[test]
fn ignored_read_state_cleanup_initialization_and_absence_stay_strict() {
    for mut actor in [
        AiCodexAppServerProtocolActor::new(65536).unwrap(),
        initialized_protocol_actor(),
        deleting_protocol_actor(),
    ] {
        actor = actor.with_ignored_read_state_notifications();
        assert!(actor.accept(&read_marker(valid_read_marker())).is_err());
        assert_eq!(actor.ignored_notification_count(), 0);
    }
    let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
    // Even a bound actor cannot ignore during an absence scan.
    actor.thread_absence_scan = Some(ThreadAbsenceScanState {
        target_fingerprint: "target".into(),
        archived: false,
        next_cursor: None,
        seen_cursor_fingerprints: BTreeSet::new(),
        pages: 0,
        records: 0,
        awaiting_response: true,
    });
    assert!(actor.accept(&read_marker(valid_read_marker())).is_err());
}

#[test]
fn ignored_read_state_initialize_bytes_are_identical() {
    // Independent pre-policy byte fixtures, including trailing newlines.
    // Dependency feature unification may enable serde_json/preserve_order;
    // both map orderings existed before this policy. Do not derive these
    // fixtures from the production opt-out list or encoder.
    let insertion_baseline = concat!(
        r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"client","title":"Client","version":"1.0.0"},"capabilities":{"optOutNotificationMethods":["#,
        r#""thread/status/changed","thread/readState/changed","thread/settings/updated","thread/goal/cleared","mcpServer/startupStatus/updated","account/rateLimits/updated","account/updated","turn/moderationMetadata"]}}}"#,
        "\n",
    );
    let sorted_baseline = concat!(
        r#"{"id":1,"method":"initialize","params":{"capabilities":{"optOutNotificationMethods":["#,
        r#""thread/status/changed","thread/readState/changed","thread/settings/updated","thread/goal/cleared","mcpServer/startupStatus/updated","account/rateLimits/updated","account/updated","turn/moderationMetadata"]},"#,
        r#""clientInfo":{"name":"client","title":"Client","version":"1.0.0"}}}"#,
        "\n",
    );
    let map_order_probe = json!({"z": 0, "a": 0});
    let insertion_order = map_order_probe.as_object().unwrap().keys().next().unwrap() == "z";
    for dynamic in [false, true] {
        let mut strict = AiCodexAppServerProtocolActor::new(65536).unwrap();
        let mut opted = AiCodexAppServerProtocolActor::new(65536)
            .unwrap()
            .with_ignored_read_state_notifications();
        let a = if dynamic {
            strict.initialize_with_dynamic_tools("client", "Client", "1.0.0")
        } else {
            strict.initialize("client", "Client", "1.0.0")
        }
        .unwrap();
        let b = if dynamic {
            opted.initialize_with_dynamic_tools("client", "Client", "1.0.0")
        } else {
            opted.initialize("client", "Client", "1.0.0")
        }
        .unwrap();
        let expected = match (insertion_order, dynamic) {
            (true, false) => insertion_baseline.to_owned(),
            (false, false) => sorted_baseline.to_owned(),
            (true, true) => {
                insertion_baseline.replacen("]}}}", r#"],"experimentalApi":true}}}"#, 1)
            }
            (false, true) => sorted_baseline.replacen(
                r#""capabilities":{"#,
                r#""capabilities":{"experimentalApi":true,"#,
                1,
            ),
        };
        assert_eq!(a, expected.as_bytes());
        assert_eq!(a, b);
    }
}
#[tokio::test]
async fn ignored_read_state_cannot_extend_deadline_or_report_clean_completion() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let entry = pool.entry(binding, registration("1.0.0")).await.unwrap();
    entry.turn_active.store(true, Ordering::Release);
    let mut actor = active_protocol_actor().with_ignored_read_state_notifications();
    let source: ProviderEventStream = Box::pin(async_stream::try_stream! {
        for _ in 0..32 {
            let inbound = actor.accept(&read_marker(valid_read_marker()))?;
            assert_eq!(inbound, AiCodexAppServerInbound::IgnoredNotification);
            tokio::task::yield_now().await;
        }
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
}

#[test]
fn protocol_encoder_has_no_generic_or_experimental_method() {
    let mut guard =
        AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
    let initialize = String::from_utf8(
        guard
            .initialize("test_client", "Test Client", "1.0.0")
            .expect("initialize should encode"),
    )
    .expect("frame should be UTF-8");
    guard
        .accept(br#"{"id":1,"result":{"userAgent":"test"}}"#)
        .expect("initialize response should bind");
    let thread = String::from_utf8(
        guard
            .start_fresh_thread(&turn())
            .expect("thread should encode"),
    )
    .expect("frame should be UTF-8");
    guard
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind the exact thread");
    guard
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind the exact thread");
    let turn = String::from_utf8(
        guard
            .start_turn("thread-1", &turn())
            .expect("turn should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(initialize.contains("\"method\":\"initialize\""));
    assert!(!initialize.contains("experimentalApi"));
    assert!(initialize.contains("\"optOutNotificationMethods\""));
    assert!(thread.contains("\"ephemeral\":true"));
    assert!(thread.contains("\"developerInstructions\":\"trusted\""));
    assert!(thread.contains("\"approvalPolicy\":\"never\""));
    assert!(thread.contains("\"sandbox\":\"read-only\""));
    assert!(!thread.contains("dynamicTools"));
    assert!(!turn.contains("trusted"));
    assert!(!turn.contains("\"model\""));
    assert!(turn.contains("\"summary\":\"none\""));
}

#[test]
fn protocol_initialization_uses_only_the_closed_notification_opt_out_profile() {
    let expected_opt_outs = json!([
        "thread/status/changed",
        "thread/readState/changed",
        "thread/settings/updated",
        "thread/goal/cleared",
        "mcpServer/startupStatus/updated",
        "account/rateLimits/updated",
        "account/updated",
        "turn/moderationMetadata",
    ]);

    let mut text_actor =
        AiCodexAppServerProtocolActor::new(64 * 1024).expect("actor should validate");
    let text: Value = serde_json::from_slice(
        &text_actor
            .initialize("test_client", "Test Client", "1.0.0")
            .expect("stable initialization should encode"),
    )
    .expect("stable initialization should be JSON");
    assert_eq!(
        text,
        json!({
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "test_client",
                    "title": "Test Client",
                    "version": "1.0.0",
                },
                "capabilities": {
                    "optOutNotificationMethods": expected_opt_outs,
                },
            },
        })
    );

    let mut dynamic_actor =
        AiCodexAppServerProtocolActor::new(64 * 1024).expect("actor should validate");
    let dynamic: Value = serde_json::from_slice(
        &dynamic_actor
            .initialize_with_dynamic_tools("test_client", "Test Client", "1.0.0")
            .expect("dynamic initialization should encode"),
    )
    .expect("dynamic initialization should be JSON");
    assert_eq!(
        dynamic,
        json!({
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {
                    "name": "test_client",
                    "title": "Test Client",
                    "version": "1.0.0",
                },
                "capabilities": {
                    "experimentalApi": true,
                    "optOutNotificationMethods": expected_opt_outs,
                },
            },
        })
    );
}

#[test]
fn protocol_admits_only_disabled_remote_control_status_during_initialization() {
    let mut before_initialize =
        AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
    assert!(matches!(
        before_initialize.accept(&remote_control_status("disabled")),
        Err(ProviderError::Rejected)
    ));

    let mut actor = initialized_protocol_actor();
    assert!(matches!(
        actor.accept(&remote_control_status("disabled")),
        Ok(AiCodexAppServerInbound::RemoteControlDisabled)
    ));
    let thread = String::from_utf8(
        actor
            .start_fresh_thread(&turn())
            .expect("locked-down thread start should encode"),
    )
    .expect("thread request should be UTF-8");
    assert!(thread.contains("\"approvalPolicy\":\"never\""));
    assert!(thread.contains("\"sandbox\":\"read-only\""));
    assert!(matches!(
        actor.accept(&remote_control_status("disabled")),
        Err(ProviderError::Rejected)
    ));

    let mut read_after_start_request = initialized_protocol_actor();
    read_after_start_request
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    assert!(matches!(
        read_after_start_request.accept(&remote_control_status("disabled")),
        Ok(AiCodexAppServerInbound::RemoteControlDisabled)
    ));
    read_after_start_request
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    assert!(matches!(
        read_after_start_request.accept(&remote_control_status("disabled")),
        Err(ProviderError::Rejected)
    ));

    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");
    let mut read_after_resume_request = initialized_protocol_actor();
    read_after_resume_request
        .resume_thread(&cursor, &turn())
        .expect("thread resume should encode");
    assert!(matches!(
        read_after_resume_request.accept(&remote_control_status("disabled")),
        Ok(AiCodexAppServerInbound::RemoteControlDisabled)
    ));
    read_after_resume_request
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should bind");
}

#[test]
fn protocol_rejects_non_disabled_or_malformed_remote_control_status() {
    for status in [
        "connecting",
        "connected",
        "errored",
        "enabled",
        "error",
        "unknown",
    ] {
        let mut actor = initialized_protocol_actor();
        assert!(matches!(
            actor.accept(&remote_control_status(status)),
            Err(ProviderError::Rejected)
        ));
    }

    let invalid_values = [
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "development",
                "installationId": "installation-1",
                "environmentId": "remote-environment",
            },
            "emittedAtMs": 1,
        }),
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "development",
                "installationId": "installation-1",
                "environmentId": null,
                "enabled": false,
            },
            "emittedAtMs": 1,
        }),
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "development",
                "installationId": "installation-1",
                "environmentId": null,
            },
            "emittedAtMs": 1,
            "remoteControl": false,
        }),
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "not a bounded identifier",
                "installationId": "installation-1",
                "environmentId": null,
            },
            "emittedAtMs": 1,
        }),
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "development",
                "installationId": "x".repeat(MAXIMUM_IDENTIFIER_BYTES + 1),
                "environmentId": null,
            },
            "emittedAtMs": 1,
        }),
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "development",
                "installationId": "installation-1",
                "environmentId": null,
            },
            "emittedAtMs": 0,
        }),
        json!({
            "method": REMOTE_CONTROL_STATUS_CHANGED,
            "params": {
                "status": "disabled",
                "serverName": "development",
                "installationId": "installation-1",
            },
            "emittedAtMs": 1,
        }),
    ];
    for invalid in invalid_values {
        let mut actor = initialized_protocol_actor();
        let frame = serde_json::to_vec(&invalid).expect("invalid fixture should encode");
        assert!(matches!(actor.accept(&frame), Err(ProviderError::Rejected)));
    }
}

#[test]
fn protocol_admits_bounded_startup_runtime_warnings_without_completing_thread_start() {
    for response_first in [true, false] {
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&turn()).unwrap();
        let warning = runtime_warning_without_timestamp(None, "Optional capability is disabled.");
        let inbound = actor
            .accept(&warning)
            .expect("sole start RPC correlates an unthreaded warning");
        assert_eq!(
            format!("{inbound:?}"),
            "AiCodexAppServerInbound::RuntimeWarning"
        );
        assert_eq!(
            actor.thread_lifecycle_phase,
            ThreadLifecyclePhase::AwaitingResponseAndStarted
        );
        assert!(actor.active_thread_id.is_none());
        assert!(matches!(
            actor.accept(&runtime_warning_notification(Some("thread-1"), "bounded")),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(actor.active_thread_id.is_none());

        let response = br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#;
        let started = thread_started_notification("thread-1");
        if response_first {
            actor.accept(response).unwrap();
        } else {
            actor.accept(&started).unwrap();
        }
        assert!(matches!(
            actor.accept(&runtime_warning_notification(Some("thread-1"), "bounded")),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
        assert!(matches!(
            actor.accept(&runtime_warning_notification(
                Some("other-thread"),
                "bounded"
            )),
            Err(ProviderError::Rejected)
        ));
        if response_first {
            actor.accept(&started).unwrap();
        } else {
            actor.accept(response).unwrap();
        }
        assert_eq!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
        assert!(matches!(
            actor.accept(&warning),
            Err(ProviderError::Rejected)
        ));
    }
}

#[test]
fn protocol_binds_threaded_startup_warnings_only_to_the_exact_lifecycle() {
    for response_first in [true, false] {
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&turn()).unwrap();
        let warning = runtime_warning_without_timestamp(Some("thread-1"), "bounded");
        actor.accept(&warning).unwrap();
        assert!(actor.active_thread_id.is_none());
        assert_eq!(actor.pending.len(), 1);
        assert_eq!(
            actor.thread_lifecycle_phase,
            ThreadLifecyclePhase::AwaitingResponseAndStarted
        );
        assert!(matches!(
            actor.accept(&runtime_warning_notification(
                Some("other-thread"),
                "bounded"
            )),
            Err(ProviderError::Rejected)
        ));
        actor.accept(&warning).unwrap();
        let response = br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#;
        let started = thread_started_notification("thread-1");
        if response_first {
            actor.accept(response).unwrap();
            assert_eq!(
                actor.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingStarted
            );
            actor.accept(&started).unwrap();
        } else {
            actor.accept(&started).unwrap();
            assert_eq!(
                actor.thread_lifecycle_phase,
                ThreadLifecyclePhase::AwaitingResponse
            );
            actor.accept(response).unwrap();
        }
        assert_eq!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
        assert!(actor.pending_start_warning_thread_id.is_none());
        assert!(matches!(
            actor.accept(&warning),
            Err(ProviderError::Rejected)
        ));
    }
}

#[test]
fn protocol_rejects_startup_warning_targets_mismatching_either_first_binding() {
    for response_first in [true, false] {
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&turn()).unwrap();
        actor
            .accept(&runtime_warning_notification(Some("thread-1"), "bounded"))
            .unwrap();
        let binding = if response_first {
            br#"{"id":2,"result":{"thread":{"id":"other-thread"}}}"#.to_vec()
        } else {
            thread_started_notification("other-thread")
        };
        assert!(matches!(
            actor.accept(&binding),
            Err(ProviderError::Rejected)
        ));
        assert!(actor.active_thread_id.is_none());
        assert_ne!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
    }
    for target in ["", " ", "bad\nthread", "bad\u{0}thread"] {
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&turn()).unwrap();
        assert!(matches!(
            actor.accept(&runtime_warning_notification(Some(target), "bounded")),
            Err(ProviderError::Rejected)
        ));
        assert!(actor.pending_start_warning_thread_id.is_none());
    }
}

#[test]
fn protocol_rejects_out_of_window_or_flooding_startup_runtime_warnings() {
    let warning = runtime_warning_without_timestamp(None, "bounded");
    let mut unbound = initialized_protocol_actor();
    assert!(matches!(
        unbound.accept(&warning),
        Err(ProviderError::Rejected)
    ));
    unbound.start_fresh_thread(&turn()).unwrap();
    for _ in 0..MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW {
        assert!(matches!(
            unbound.accept(&warning),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
    }
    assert!(matches!(
        unbound.accept(&warning),
        Err(ProviderError::Rejected)
    ));
    assert_eq!(
        unbound.thread_lifecycle_phase,
        ThreadLifecyclePhase::AwaitingResponseAndStarted
    );
}

#[test]
fn protocol_admits_only_content_free_runtime_warnings_during_a_correlated_turn() {
    let mut actor = initialized_protocol_actor();
    actor
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");

    let warning = runtime_warning_notification(
        Some("thread-1"),
        "Code Mode is unavailable and remains disabled.",
    );
    assert!(matches!(
        actor.accept(&warning),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        actor.accept(&runtime_warning_without_timestamp(
            Some("thread-1"),
            "Still outside the warning admission window."
        )),
        Err(ProviderError::Rejected)
    ));

    actor
        .start_turn("thread-1", &turn())
        .expect("turn should begin the warning admission window");
    let inbound = actor
        .accept(&warning)
        .expect("correlated pending-turn warning should be admitted");
    assert!(matches!(inbound, AiCodexAppServerInbound::RuntimeWarning));
    assert_eq!(
        format!("{inbound:?}"),
        "AiCodexAppServerInbound::RuntimeWarning"
    );
    assert!(!format!("{inbound:?}").contains("Code Mode"));
    assert!(matches!(
        actor.accept(&runtime_warning_notification(None, "Still unavailable.")),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    assert!(matches!(
        actor.accept(&runtime_warning_without_timestamp(
            Some("thread-1"),
            "Timestamp metadata is optional for this warning."
        )),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    assert!(matches!(
        actor.accept(&lifecycle_notification(
            RUNTIME_WARNING,
            json!({"threadId": null, "message": "Still safely unavailable."}),
        )),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));

    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&turn_started_notification("thread-1", "turn-1"))
        .expect("turn notification should bind");
    assert!(matches!(
        actor.accept(&runtime_warning_notification(
            Some("thread-1"),
            "Warning while the correlated turn is active.",
        )),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    actor
        .accept(&turn_completed_notification("thread-1", "turn-1"))
        .expect("turn should complete");
    assert!(matches!(
        actor.accept(&warning),
        Err(ProviderError::Rejected)
    ));

    actor
        .start_turn("thread-1", &turn())
        .expect("a later turn should have an independent warning budget");
    assert!(matches!(
        actor.accept(&warning),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
}

#[test]
fn protocol_rejects_malformed_mismatched_late_or_flooding_runtime_warnings() {
    let malformed = [
        br#"{"emittedAtMs":null,"method":"warning","params":{"message":"bounded"}}"#.as_slice(),
        br#"{"emittedAtMs":0,"method":"warning","params":{"message":"bounded"}}"#,
        br#"{"emittedAtMs":-1,"method":"warning","params":{"message":"bounded"}}"#,
        br#"{"emittedAtMs":9223372036854775808,"method":"warning","params":{"message":"bounded"}}"#,
        br#"{"emittedAtMs":"1","method":"warning","params":{"message":"bounded"}}"#,
        br#"{"emittedAtMs":1,"emittedAtMs":2,"method":"warning","params":{"message":"bounded"}}"#,
        br#"{"emittedAtMs":1,"method":"warning","params":{"message":"bounded"},"extra":true}"#,
        br#"{"emittedAtMs":1,"method":"warning","params":{}}"#,
        br#"{"emittedAtMs":1,"method":"warning","params":{"message":"bounded","extra":true}}"#,
        br#"{"emittedAtMs":1,"method":"warning","params":{"message":"bounded","threadId":7}}"#,
    ];
    for frame in malformed {
        let mut actor = active_protocol_actor();
        assert!(matches!(actor.accept(frame), Err(ProviderError::Rejected)));
    }

    for message in ["", "   ", "contains\ncontrol", "contains\u{7f}control"] {
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&runtime_warning_notification(Some("thread-1"), message)),
            Err(ProviderError::Rejected)
        ));
    }
    let mut oversized = active_protocol_actor();
    assert!(matches!(
        oversized.accept(&runtime_warning_notification(
            Some("thread-1"),
            &"x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES + 1),
        )),
        Err(ProviderError::Rejected)
    ));
    let mut mismatched = active_protocol_actor();
    assert!(matches!(
        mismatched.accept(&runtime_warning_notification(
            Some("thread-other"),
            "bounded",
        )),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        mismatched.accept(&runtime_warning_without_timestamp(
            Some("thread-other"),
            "bounded",
        )),
        Err(ProviderError::Rejected)
    ));

    let mut count_limited = active_protocol_actor();
    for _ in 0..MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW {
        assert!(matches!(
            count_limited.accept(&runtime_warning_notification(None, "bounded")),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
    }
    assert!(matches!(
        count_limited.accept(&runtime_warning_notification(None, "one too many")),
        Err(ProviderError::Rejected)
    ));

    let mut byte_limited = active_protocol_actor();
    let maximum_message = "x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES);
    for _ in 0..(MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW / MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES) {
        assert!(matches!(
            byte_limited.accept(&runtime_warning_notification(None, &maximum_message)),
            Ok(AiCodexAppServerInbound::RuntimeWarning)
        ));
    }
    assert!(matches!(
        byte_limited.accept(&runtime_warning_notification(None, "overflow")),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_accepts_schema_optional_outer_notification_timestamps() {
    let mut actor = initialized_protocol_actor();
    actor
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            "thread/started",
            json!({"thread": {"id": "thread-1"}}),
        ))
        .expect("thread notification should not require an outer timestamp");
    actor
        .start_turn("thread-1", &turn())
        .expect("turn should encode");
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            "turn/started",
            json!({
                "threadId": "thread-1",
                "turn": {"id": "turn-1", "items": [], "status": "inProgress"},
            }),
        ))
        .expect("turn notification should not require an outer timestamp");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
        ))
        .expect("item start should not require an outer timestamp");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            "item/agentMessage/delta",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "itemId": "item-1",
                "delta": "hello",
            }),
        ))
        .expect("message delta should not require an outer timestamp");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            THREAD_TOKEN_USAGE_UPDATED,
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "tokenUsage": {
                    "last": {
                        "cacheWriteInputTokens": 0,
                        "cachedInputTokens": 0,
                        "inputTokens": 1,
                        "outputTokens": 1,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 2,
                    },
                    "total": {
                        "cacheWriteInputTokens": 0,
                        "cachedInputTokens": 0,
                        "inputTokens": 1,
                        "outputTokens": 1,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 2,
                    },
                    "modelContextWindow": 128000,
                },
            }),
        ))
        .expect("usage should not require an outer timestamp");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 2,
                "item": {"id": "item-1", "type": "agentMessage", "text": "hello"},
            }),
        ))
        .expect("item completion should not require an outer timestamp");
    actor
        .accept(&lifecycle_notification_without_timestamp(
            "turn/completed",
            json!({
                "threadId": "thread-1",
                "turn": {"id": "turn-1", "items": [], "status": "completed"},
            }),
        ))
        .expect("turn completion should not require an outer timestamp");
}

#[test]
fn protocol_rejects_invalid_present_outer_notification_timestamps() {
    let malformed = [
        br#"{"emittedAtMs":null,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#.as_slice(),
        br#"{"emittedAtMs":0,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
        br#"{"emittedAtMs":-1,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
        br#"{"emittedAtMs":9223372036854775808,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
        br#"{"emittedAtMs":"1","method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
        br#"{"emittedAtMs":1,"emittedAtMs":2,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}}}"#,
        br#"{"emittedAtMs":1,"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","startedAtMs":1,"item":{"id":"item-1","type":"agentMessage","text":""}},"extra":true}"#,
    ];
    for frame in malformed {
        let mut actor = active_protocol_actor();
        assert!(matches!(actor.accept(frame), Err(ProviderError::Rejected)));
    }

    let invalid_inner_timestamps = [
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": null,
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": 0,
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": -1,
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": "1",
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": 9223372036854775808_u64,
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
    ];
    for params in invalid_inner_timestamps {
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&lifecycle_notification_without_timestamp(
                "item/started",
                params,
            )),
            Err(ProviderError::Rejected)
        ));
    }

    let mut forbidden = active_protocol_actor();
    assert!(matches!(
        forbidden.accept(&lifecycle_notification_without_timestamp(
            "turn/steer",
            json!({}),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_admits_one_content_free_retained_usage_snapshot_without_recharging_it() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("cursor should validate");
    let mut actor = initialized_protocol_actor();
    actor
        .resume_thread(&cursor, &turn())
        .expect("resume should begin a retained lifecycle");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should bind");
    let snapshot = token_usage_notification("thread-retained-1", "turn-previous");
    let inbound = actor
        .accept(&snapshot)
        .expect("one retained cumulative snapshot should be admitted");
    assert_eq!(
        inbound,
        AiCodexAppServerInbound::RetainedResumeUsageSnapshot
    );
    assert_eq!(
        format!("{inbound:?}"),
        "AiCodexAppServerInbound::RetainedResumeUsageSnapshot"
    );
    assert!(matches!(
        actor.accept(&snapshot),
        Err(ProviderError::Rejected)
    ));
    assert_eq!(actor.thread_lifecycle_phase, ThreadLifecyclePhase::Complete);
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("a provider that also emits thread started remains supported");
    assert!(matches!(
        actor.accept(&thread_started_notification("thread-retained-1")),
        Err(ProviderError::Rejected)
    ));
    actor
        .start_turn("thread-retained-1", &turn())
        .expect("the new turn should start");
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-current"}}}"#)
        .expect("turn response should bind");
    actor
        .accept(&turn_started_notification(
            "thread-retained-1",
            "turn-current",
        ))
        .expect("turn notification should bind");
    assert!(matches!(
        actor.accept(&token_usage_notification(
            "thread-retained-1",
            "turn-current",
        )),
        Ok(AiCodexAppServerInbound::Notification { ref method, .. })
            if method == THREAD_TOKEN_USAGE_UPDATED
    ));

    let mut notification_first = initialized_protocol_actor();
    notification_first
        .resume_thread(&cursor, &turn())
        .expect("resume should begin");
    assert!(matches!(
        notification_first.accept(&snapshot),
        Ok(AiCodexAppServerInbound::RetainedResumeUsageSnapshot)
    ));
    notification_first
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("thread notification should bind first");
    notification_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("thread response should complete the lifecycle");

    let mut snapshot_first = initialized_protocol_actor();
    snapshot_first
        .resume_thread(&cursor, &turn())
        .expect("snapshot-first resume should begin");
    snapshot_first
        .accept(&snapshot)
        .expect("snapshot may precede the response");
    snapshot_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("response should complete snapshot-first resume");
    snapshot_first
        .start_turn("thread-retained-1", &turn())
        .expect("snapshot-first resume should permit a bounded turn");

    let mut fallback_consumed = initialized_protocol_actor();
    fallback_consumed
        .resume_thread(&cursor, &turn())
        .expect("fallback fixture resume should begin");
    fallback_consumed
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should bind");
    fallback_consumed
        .accept(&snapshot)
        .expect("usage snapshot should make a direct turn available");
    fallback_consumed
        .start_turn("thread-retained-1", &turn())
        .expect("turn start should consume the resume fallback");
    assert!(matches!(
        fallback_consumed.accept(&thread_started_notification("thread-retained-1")),
        Err(ProviderError::Rejected)
    ));

    let mut new_thread = initialized_protocol_actor();
    new_thread
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &AiCodexAppServerBootstrapInstructions::disabled(),
            &[],
        )
        .expect("new persistent thread should start");
    new_thread
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-new"}}}"#)
        .expect("new thread response should bind");
    assert!(matches!(
        new_thread.accept(&token_usage_notification("thread-new", "turn-empty")),
        Err(ProviderError::Rejected)
    ));
    assert_eq!(
        new_thread.thread_lifecycle_phase,
        ThreadLifecyclePhase::AwaitingStarted
    );
    new_thread
        .accept(&thread_started_notification("thread-new"))
        .expect("usage cannot replace new-thread lifecycle evidence");

    let mut negative = initialized_protocol_actor();
    negative
        .resume_thread(&cursor, &turn())
        .expect("negative fixture resume should begin");
    let mut invalid_usage: Value = serde_json::from_slice(&token_usage_notification(
        "thread-retained-1",
        "turn-previous",
    ))
    .expect("usage fixture should decode");
    *invalid_usage
        .pointer_mut("/params/tokenUsage/last/inputTokens")
        .expect("input token field should exist") = json!(-1);
    assert!(matches!(
        negative.accept(&serde_json::to_vec(&invalid_usage).expect("invalid usage should encode")),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_admits_runtime_warning_after_strict_retained_resume() {
    let mut actor = initialized_protocol_actor();
    actor
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &trusted_bootstrap(),
            &[],
        )
        .expect("persistent empty thread should encode");
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("thread notification should bind");
    actor
        .start_turn("thread-retained-1", &turn())
        .expect("newly bound first turn should start directly");
    actor
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
        .expect("first turn response should bind");
    actor
        .accept(&turn_started_notification("thread-retained-1", "turn-1"))
        .expect("first turn notification should bind");
    actor
        .accept(&turn_completed_notification("thread-retained-1", "turn-1"))
        .expect("first turn should complete");

    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("cursor should validate");
    actor
        .resume_thread(&cursor, &turn())
        .expect("later retained lifecycle should resume");
    actor
        .accept(br#"{"id":4,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should bind");
    actor
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("resume notification should bind");
    actor
        .start_turn("thread-retained-1", &turn())
        .expect("resumed turn should start");
    assert!(matches!(
        actor.accept(&runtime_warning_notification(
            Some("thread-retained-1"),
            "Code Mode remains unavailable after resume.",
        )),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
}

#[test]
fn protocol_deprecation_notice_is_bounded_content_free_and_resume_correlated() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .unwrap();
    let resume = || {
        let mut actor = initialized_protocol_actor();
        actor.resume_thread(&cursor, &turn()).unwrap();
        actor
    };
    let notice = |params| lifecycle_notification(DEPRECATION_NOTICE, params);
    let frame = notice(
        json!({"summary":"Deprecated resume option", "details":"Use its replacement.\nNo action required."}),
    );
    for started_first in [false, true] {
        let mut actor = resume();
        if started_first {
            actor
                .accept(&thread_started_notification("thread-retained-1"))
                .unwrap();
        }
        let inbound = actor.accept(&frame).unwrap();
        assert!(matches!(inbound, AiCodexAppServerInbound::RuntimeWarning));
        assert_eq!(
            format!("{inbound:?}"),
            "AiCodexAppServerInbound::RuntimeWarning"
        );
        assert!(!actor.retained_resume_ready(&cursor));
        actor
            .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
            .unwrap();
        assert!(actor.accept(&frame).is_err());
        if !started_first {
            actor
                .accept(&thread_started_notification("thread-retained-1"))
                .unwrap();
        }
        assert!(actor.retained_resume_ready(&cursor));
    }
    assert!(initialized_protocol_actor().accept(&frame).is_err());
    let mut uninitialized = AiCodexAppServerProtocolActor::new(64 * 1024).unwrap();
    assert!(uninitialized.accept(&frame).is_err());
    let mut fresh = initialized_protocol_actor();
    fresh.start_fresh_thread(&turn()).unwrap();
    assert!(fresh.accept(&frame).is_err());
    fresh
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .unwrap();
    fresh
        .accept(&thread_started_notification("thread-1"))
        .unwrap();
    fresh.start_turn("thread-1", &turn()).unwrap();
    assert!(fresh.accept(&frame).is_err());

    for params in [
        json!({"summary":"valid"}),
        json!({"summary":"valid", "details":null}),
    ] {
        assert!(resume().accept(&notice(params)).is_ok());
    }
    for params in [
        json!({}),
        json!({"summary":null}),
        json!({"summary":" "}),
        json!({"summary":"bad\ntext"}),
        json!({"summary":"valid", "details":4}),
        json!({"summary":"valid", "details":"bad\u{0000}text"}),
        json!({"summary":"valid", "threadId":"thread-retained-1"}),
        json!({"summary":"valid", "details":"x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES)}),
    ] {
        assert!(resume().accept(&notice(params)).is_err());
    }
    let mut count = resume();
    count
        .accept(&runtime_warning_notification(None, "shared budget"))
        .unwrap();
    for _ in 1..MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW {
        count.accept(&frame).unwrap();
    }
    assert!(count.accept(&frame).is_err());
    let mut bytes = resume();
    let large = notice(json!({"summary":"x".repeat(MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES)}));
    for _ in 0..MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW / MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES {
        bytes.accept(&large).unwrap();
    }
    assert!(bytes.accept(&frame).is_err());
}

#[test]
fn protocol_admits_bounded_runtime_warning_in_every_exact_resume_interleaving() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("cursor should validate");
    let warning = runtime_warning_notification(
        Some("thread-retained-1"),
        "A bounded runtime feature remains unavailable.",
    );

    let mut warning_first = initialized_protocol_actor();
    warning_first
        .resume_thread(&cursor, &turn())
        .expect("warning-first resume should begin");
    assert!(matches!(
        warning_first.accept(&warning),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    assert!(!warning_first.retained_resume_ready(&cursor));
    warning_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("response should remain required after warning");
    assert!(!warning_first.retained_resume_ready(&cursor));
    warning_first
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("started notification should complete warning-first resume");
    assert!(warning_first.retained_resume_ready(&cursor));

    let mut response_first = initialized_protocol_actor();
    response_first
        .resume_thread(&cursor, &turn())
        .expect("response-first resume should begin");
    response_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("response should bind");
    assert!(matches!(
        response_first.accept(&runtime_warning_without_timestamp(
            None,
            "The schema permits this warning timestamp to be absent.",
        )),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    assert!(!response_first.retained_resume_ready(&cursor));
    response_first
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("started notification should remain required");
    assert!(response_first.retained_resume_ready(&cursor));

    let mut started_first = initialized_protocol_actor();
    started_first
        .resume_thread(&cursor, &turn())
        .expect("started-first resume should begin");
    started_first
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("started notification should bind first");
    assert!(matches!(
        started_first.accept(&warning),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    assert!(!started_first.retained_resume_ready(&cursor));
    started_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("response should remain required after warning");
    assert!(started_first.retained_resume_ready(&cursor));
}

#[test]
fn protocol_keeps_warnings_closed_outside_correlated_start_resume_or_turn_windows() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("cursor should validate");
    let warning = runtime_warning_notification(
        Some("thread-retained-1"),
        "A bounded runtime feature remains unavailable.",
    );

    let mut mismatched = initialized_protocol_actor();
    mismatched
        .resume_thread(&cursor, &turn())
        .expect("mismatch fixture should begin resume");
    assert!(matches!(
        mismatched.accept(&runtime_warning_notification(
            Some("thread-other"),
            "A warning for another thread must not cross this window.",
        )),
        Err(ProviderError::Rejected)
    ));
    assert!(!mismatched.retained_resume_ready(&cursor));

    let mut idle = initialized_protocol_actor();
    assert!(matches!(
        idle.accept(&runtime_warning_notification(
            None,
            "No correlated thread operation."
        )),
        Err(ProviderError::Rejected)
    ));

    let mut new_thread = initialized_protocol_actor();
    new_thread
        .start_persistent_empty_thread(
            "model-1",
            ModelReasoningEffort::Unspecified,
            &trusted_bootstrap(),
            &[],
        )
        .expect("new-thread fixture should begin");
    assert!(matches!(
        new_thread.accept(&runtime_warning_notification(
            None,
            "A correlated startup warning."
        )),
        Ok(AiCodexAppServerInbound::RuntimeWarning)
    ));
    new_thread
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-new"}}}"#)
        .expect("start response remains required");
    new_thread
        .accept(&thread_started_notification("thread-new"))
        .expect("started notification remains required");
    assert!(matches!(
        new_thread.accept(&runtime_warning_notification(
            None,
            "Completed start is idle."
        )),
        Err(ProviderError::Rejected)
    ));

    let mut deleting = initialized_protocol_actor();
    deleting
        .resume_thread(&cursor, &turn())
        .expect("delete fixture resume should begin");
    deleting
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("delete fixture response should bind");
    deleting
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("delete fixture started should bind");
    deleting
        .delete_thread(&cursor)
        .expect("delete fixture should enter deletion window");
    assert!(matches!(
        deleting.accept(&warning),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_accepts_timestamped_thread_started_in_either_correlated_order() {
    let mut response_first = initialized_protocol_actor();
    response_first
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    response_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    let started = thread_started_notification("thread-1");
    assert!(matches!(
        response_first.accept(&started),
        Ok(AiCodexAppServerInbound::Notification { method, params })
            if method == "thread/started"
                && params.pointer("/thread/id").and_then(Value::as_str) == Some("thread-1")
                && params.get("emittedAtMs").is_none()
    ));
    assert!(matches!(
        response_first.accept(&started),
        Err(ProviderError::Rejected)
    ));

    let mut notification_first = initialized_protocol_actor();
    notification_first
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    notification_first
        .accept(&thread_started_notification("thread-2"))
        .expect("notification may precede its correlated response");
    notification_first
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-2"}}}"#)
        .expect("matching response should bind after the notification");

    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-1")
            .expect("retained cursor should validate");
    let mut resumed = initialized_protocol_actor();
    resumed
        .resume_thread(&cursor, &turn())
        .expect("thread resume should encode");
    resumed
        .accept(&thread_started_notification("thread-retained-1"))
        .expect("resume notification may precede its response");
    resumed
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-1"}}}"#)
        .expect("resume response should match the protected cursor");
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
fn moderation_metadata_opt_out_still_fails_closed_if_the_peer_ignores_it() {
    let mut actor = active_protocol_actor();
    assert!(matches!(
        actor.accept(&lifecycle_notification(
            "turn/moderationMetadata",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "metadata": {"generation": {}, "prompt": {}, "tool_call": {}, "tool_response": {}},
            }),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn account_status_opt_out_never_accepts_auth_control_or_hides_errors() {
    for auth_mode in [json!("chatgpt"), json!("apikey"), Value::Null] {
        let mut actor = initialized_protocol_actor();
        actor.start_fresh_thread(&turn()).unwrap();
        assert!(
            matches!(
                actor.accept(&lifecycle_notification(
                    "account/updated",
                    json!({"authMode": auth_mode, "planType": null}),
                )),
                Err(ProviderError::Rejected)
            ),
            "a server ignoring the negotiated opt-out still fails closed"
        );
    }
    let mut actor = initialized_protocol_actor();
    actor.start_fresh_thread(&turn()).unwrap();
    assert!(matches!(
        actor.accept(
            br#"{"id":2,"error":{"code":401,"message":"synthetic authentication failure"}}"#
        ),
        Err(ProviderError::Rejected)
    ));
    let mut actor = initialized_protocol_actor();
    assert!(matches!(
        actor.accept(br#"{"id":40,"method":"account/chatgptAuthTokens/refresh","params":{}}"#),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_rejects_invalid_lifecycle_envelopes_and_thread_correlation() {
    let invalid_frames: [&[u8]; 6] = [
        br#"{"emittedAtMs":0,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
        br#"{"emittedAtMs":-1,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
        br#"{"emittedAtMs":9223372036854775808,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
        br#"{"emittedAtMs":"1","method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
        br#"{"emittedAtMs":1,"emittedAtMs":2,"method":"thread/started","params":{"thread":{"id":"thread-1"}}}"#,
        br#"{"emittedAtMs":1,"method":"thread/started","params":{"thread":{"id":"thread-1"}},"unexpected":true}"#,
    ];
    for frame in invalid_frames {
        let mut actor = initialized_protocol_actor();
        actor
            .start_fresh_thread(&turn())
            .expect("thread start should encode");
        assert!(matches!(actor.accept(frame), Err(ProviderError::Rejected)));
    }

    let mut unknown = initialized_protocol_actor();
    assert!(matches!(
        unknown.accept(&lifecycle_notification("thread/unknown", json!({}))),
        Err(ProviderError::Rejected)
    ));

    let mut response_first_mismatch = initialized_protocol_actor();
    response_first_mismatch
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    response_first_mismatch
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    assert!(matches!(
        response_first_mismatch.accept(&thread_started_notification("thread-other")),
        Err(ProviderError::Rejected)
    ));

    let mut notification_first_mismatch = initialized_protocol_actor();
    notification_first_mismatch
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    notification_first_mismatch
        .accept(&thread_started_notification("thread-other"))
        .expect("first notification binds its claimed thread");
    assert!(matches!(
        notification_first_mismatch.accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#),
        Err(ProviderError::Rejected)
    ));

    let mut after_delete = initialized_protocol_actor();
    after_delete
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    after_delete
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    after_delete
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-1")
        .expect("cursor should validate");
    after_delete
        .delete_thread(&cursor)
        .expect("thread delete should encode");
    after_delete
        .accept(br#"{"id":3,"result":{}}"#)
        .expect("thread delete response should bind");
    assert!(matches!(
        after_delete.accept(&thread_started_notification("thread-1")),
        Err(ProviderError::Rejected)
    ));

    let mut malformed_delete = deleting_protocol_actor();
    assert!(matches!(
        malformed_delete.accept(br#"{"id":3,"result":{"deleted":true}}"#),
        Err(ProviderError::Rejected)
    ));

    for status in ["idle", "systemError", "active", "notLoaded", "unknown"] {
        let mut deleting = deleting_protocol_actor();
        let status = if status == "active" {
            json!({"type": status, "activeFlags": []})
        } else {
            json!({"type": status})
        };
        assert!(matches!(
            deleting.accept(&lifecycle_notification(
                "thread/status/changed",
                json!({"threadId": "thread-1", "status": status}),
            )),
            Err(ProviderError::Rejected)
        ));
    }
    let mut wrong_status_thread = deleting_protocol_actor();
    assert!(matches!(
        wrong_status_thread.accept(&thread_status_notification(
            "thread-other",
            json!({"type": "notLoaded"}),
        )),
        Err(ProviderError::Rejected)
    ));
    let mut extra_status_field = deleting_protocol_actor();
    assert!(matches!(
        extra_status_field.accept(&lifecycle_notification(
            "thread/status/changed",
            json!({
                "threadId": "thread-1",
                "status": {"type": "notLoaded", "activeFlags": []},
            }),
        )),
        Err(ProviderError::Rejected)
    ));

    let mut mcp = active_protocol_actor();
    assert!(matches!(
        mcp.accept(&lifecycle_notification(
            "mcpServer/startupStatus/updated",
            json!({
                "threadId": "thread-1",
                "name": "untrusted",
                "status": "ready",
                "error": null,
                "failureReason": null,
            }),
        )),
        Err(ProviderError::Rejected)
    ));

    let mut account_limits = active_protocol_actor();
    assert!(matches!(
        account_limits.accept(&lifecycle_notification(
            "account/rateLimits/updated",
            json!({"rateLimits": {"primary": {"usedPercent": 1.0}}}),
        )),
        Err(ProviderError::Rejected)
    ));

    let mut thread_settings = active_protocol_actor();
    assert!(matches!(
        thread_settings.accept(&lifecycle_notification(
            "thread/settings/updated",
            json!({"threadId": "thread-1", "threadSettings": {"summary": "none"}}),
        )),
        Err(ProviderError::Rejected)
    ));

    let mut thread_goal = active_protocol_actor();
    assert!(matches!(
        thread_goal.accept(&lifecycle_notification(
            "thread/goal/cleared",
            json!({"threadId": "thread-1"}),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_rejects_every_forbidden_item_and_server_request() {
    let forbidden_items = [
        "commandExecution",
        "fileChange",
        "mcpToolCall",
        "dynamicToolCall",
        "collabToolCall",
        "webSearch",
        "imageView",
    ];
    for item_type in forbidden_items {
        let mut guard = active_protocol_actor();
        let frame = lifecycle_notification(
            "item/started",
            json!({
                "item": {"type": item_type, "id": "item-1"},
                "startedAtMs": 1,
                "threadId": "thread-1",
                "turnId": "turn-1",
            }),
        );
        assert!(matches!(guard.accept(&frame), Err(ProviderError::Rejected)));
    }

    let mut guard =
        AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
    let server_request = br#"{"id":7,"method":"item/tool/call","params":{}}"#;
    assert!(matches!(
        guard.accept(server_request),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn direct_dynamic_tool_turn_rejects_every_native_item_surface() {
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic request should convert");
    for item_type in [
        "commandExecution",
        "fileChange",
        "mcpToolCall",
        "collabToolCall",
        "webSearch",
        "imageView",
    ] {
        for (method, timestamp) in [
            ("item/started", "startedAtMs"),
            ("item/completed", "completedAtMs"),
        ] {
            let mut actor = initialized_protocol_actor();
            let thread_id = start_bound_dynamic_thread(&mut actor, input.tools());
            start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-native-1", 3);
            let mut params = json!({
                "item": {"type": item_type, "id": "native-item-1"},
                "threadId": thread_id,
                "turnId": "turn-native-1",
            });
            params
                .as_object_mut()
                .expect("native item params should be an object")
                .insert(timestamp.to_owned(), json!(1));
            let frame = lifecycle_notification(method, params);
            assert!(
                matches!(actor.accept(&frame), Err(ProviderError::Rejected)),
                "native item {item_type} at {method} must fail the direct dynamic-tool turn"
            );
        }
    }
}

#[test]
fn protocol_accepts_only_correlated_responses_and_allowlisted_notifications() {
    let mut unbound =
        AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
    let delta = lifecycle_notification(
        "item/agentMessage/delta",
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "itemId": "item-1",
            "delta": "hello",
        }),
    );
    assert!(matches!(
        unbound.accept(&delta),
        Err(ProviderError::Rejected)
    ));

    let mut guard =
        AiCodexAppServerProtocolActor::new(16 * 1024).expect("test guard should validate");
    guard
        .initialize("test_client", "Test Client", "1.0.0")
        .expect("initialize should encode");
    let response = br#"{"id":1,"result":{"userAgent":"test"}}"#;
    assert!(matches!(
        guard.accept(response),
        Ok(AiCodexAppServerInbound::Response {
            method: "initialize",
            ..
        })
    ));
    assert!(matches!(
        guard.accept(response),
        Err(ProviderError::Rejected)
    ));

    guard
        .start_fresh_thread(&turn())
        .expect("thread request should encode");
    guard
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    guard
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    guard
        .start_turn("thread-1", &turn())
        .expect("turn request should encode");
    guard
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#)
        .expect("turn response should bind");
    guard
        .accept(&turn_started_notification("thread-1", "turn-1"))
        .expect("turn notification should bind");
    guard
        .accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {"id": "item-1", "type": "agentMessage", "text": ""},
            }),
        ))
        .expect("agent message lifecycle should bind");
    assert!(matches!(
        guard.accept(&delta),
        Ok(AiCodexAppServerInbound::Notification { .. })
    ));
    let unknown = lifecycle_notification("turn/steer", json!({}));
    assert!(matches!(
        guard.accept(&unknown),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_fences_timestamped_turn_item_usage_completion_and_interruption() {
    let mut actor = active_protocol_actor();
    assert!(matches!(
        actor.accept(&turn_started_notification("thread-1", "turn-1")),
        Err(ProviderError::Rejected)
    ));

    let item_started = lifecycle_notification(
        "item/started",
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": 1,
            "item": {"id": "item-1", "type": "agentMessage", "text": ""},
        }),
    );
    actor
        .accept(&item_started)
        .expect("first exact item lifecycle should be admitted");
    assert!(matches!(
        actor.accept(&item_started),
        Err(ProviderError::Rejected)
    ));

    actor
        .accept(&lifecycle_notification(
            "item/agentMessage/delta",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "itemId": "item-1",
                "delta": "hello",
            }),
        ))
        .expect("delta should bind to the active agent-message item");
    actor
        .accept(&lifecycle_notification(
            "thread/tokenUsage/updated",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "tokenUsage": {
                    "last": {
                        "cachedInputTokens": 0,
                        "inputTokens": 1,
                        "outputTokens": 1,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 2,
                    },
                    "total": {
                        "cachedInputTokens": 0,
                        "inputTokens": 1,
                        "outputTokens": 1,
                        "reasoningOutputTokens": 0,
                        "totalTokens": 2,
                    },
                },
            }),
        ))
        .expect("usage should remain bound to the active turn");

    let item_completed = lifecycle_notification(
        "item/completed",
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "completedAtMs": 2,
            "item": {"id": "item-1", "type": "agentMessage", "text": "hello"},
        }),
    );
    actor
        .accept(&item_completed)
        .expect("matching item completion should be admitted");
    assert!(matches!(
        actor.accept(&item_completed),
        Err(ProviderError::Rejected)
    ));

    actor
        .interrupt_turn("thread-1", "turn-1")
        .expect("exact turn interruption should encode");
    actor
        .accept(br#"{"id":4,"result":{}}"#)
        .expect("interruption response should correlate");
    let completed = lifecycle_notification(
        "turn/completed",
        json!({
            "threadId": "thread-1",
            "turn": {
                "id": "turn-1",
                "items": [],
                "status": "interrupted",
            },
        }),
    );
    actor
        .accept(&completed)
        .expect("interrupted terminal turn should be admitted once");
    assert!(matches!(
        actor.accept(&completed),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        actor.accept(&lifecycle_notification(
            "item/agentMessage/delta",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "itemId": "item-1",
                "delta": "late",
            }),
        )),
        Err(ProviderError::Rejected)
    ));

    let mut mismatched = active_protocol_actor();
    assert!(matches!(
        mismatched.accept(&lifecycle_notification(
            "thread/tokenUsage/updated",
            json!({
                "threadId": "thread-other",
                "turnId": "turn-1",
                "tokenUsage": {},
            }),
        )),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        mismatched.accept(&lifecycle_notification(
            "thread/tokenUsage/updated",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-other",
                "tokenUsage": {},
            }),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_reopens_only_completed_agent_message_identifiers_within_the_turn_bound() {
    let started = |timestamp: i64, item_type: &str| {
        lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": timestamp,
                "item": {"id": "message-reused", "type": item_type, "text": ""},
            }),
        )
    };
    let completed = |timestamp: i64| {
        lifecycle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": timestamp,
                "item": {
                    "id": "message-reused",
                    "type": "agentMessage",
                    "text": "complete",
                },
            }),
        )
    };

    let mut actor = active_protocol_actor();
    actor
        .accept(&started(1, "agentMessage"))
        .expect("first agent-message lifecycle should start");
    actor
        .accept(&completed(2))
        .expect("first agent-message lifecycle should complete");
    actor
        .accept(&started(3, "agentMessage"))
        .expect("a later agent-message segment may reuse the completed identifier");
    actor
        .accept(&lifecycle_notification(
            "item/agentMessage/delta",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "itemId": "message-reused",
                "delta": "continued",
            }),
        ))
        .expect("the reopened identifier should bind subsequent text deltas");
    actor
        .accept(&completed(4))
        .expect("the reopened lifecycle should complete");
    assert!(matches!(
        actor.accept(&started(5, "userMessage")),
        Err(ProviderError::Rejected)
    ));

    let mut bounded = active_protocol_actor();
    for occurrence in 0..MAXIMUM_TEXT_BLOCKS {
        let started_at = i64::try_from(occurrence * 2 + 1).expect("test timestamp should fit");
        let completed_at = started_at + 1;
        bounded
            .accept(&started(started_at, "agentMessage"))
            .expect("bounded reused lifecycle should start");
        bounded
            .accept(&completed(completed_at))
            .expect("bounded reused lifecycle should complete");
    }
    assert!(matches!(
        bounded.accept(&started(10_000, "agentMessage")),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn experimental_protocol_admits_only_an_exact_offered_dynamic_call_and_response() {
    let mut guard =
        AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
    let initialize = String::from_utf8(
        guard
            .initialize_with_dynamic_tools("test_client", "Test Client", "1.0.0")
            .expect("experimental initialize should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(initialize.contains("\"experimentalApi\":true"));
    guard
        .accept(br#"{"id":1,"result":{"userAgent":"test"}}"#)
        .expect("initialize response should bind");
    guard
        .initialized()
        .expect("initialized notification should encode");
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic request should convert");
    let start = String::from_utf8(
        guard
            .start_dynamic_thread(&input)
            .expect("dynamic thread should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(start.contains("\"dynamicTools\""));
    assert!(start.contains("\"inventory_count\""));
    assert!(start.contains("\"ephemeral\":true"));
    assert!(start.contains("\"approvalPolicy\":\"never\""));
    assert!(start.contains("\"sandbox\":\"read-only\""));
    let start_value: Value =
        serde_json::from_str(start.trim()).expect("dynamic start should remain valid JSON");
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        assert_eq!(
            start_value.pointer(&format!("/params/config/features.{feature}")),
            Some(&Value::Bool(false)),
            "thread config must disable native feature {feature}"
        );
    }
    assert_eq!(
        start_value.pointer("/params/environments"),
        Some(&json!([]))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.shell_tool"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.unified_exec"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.code_mode"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.code_mode_host"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.code_mode_only"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.apps"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.browser_use"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.computer_use"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/tools.update_plan.enabled"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/web_search"),
        Some(&Value::String("disabled".to_owned()))
    );
    guard
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    guard
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    let turn = String::from_utf8(
        guard
            .start_turn("thread-1", &input)
            .expect("turn request should encode"),
    )
    .expect("turn frame should be UTF-8");
    let turn_value: Value =
        serde_json::from_str(turn.trim()).expect("turn should remain valid JSON");
    assert_eq!(turn_value.pointer("/params/environments"), Some(&json!([])));
    guard
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-dynamic-1"}}}"#)
        .expect("turn response should bind");
    guard
        .accept(&turn_started_notification("thread-1", "turn-dynamic-1"))
        .expect("turn notification should bind");

    let started = lifecycle_notification(
        "item/started",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "id": "call-dynamic-1",
                "namespace": null,
                "status": "inProgress",
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "startedAtMs": 1,
            "threadId": "thread-1",
            "turnId": "turn-dynamic-1"
        }),
    );
    assert!(matches!(
        guard.accept(&started),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: false,
            ..
        })
    ));

    let request = serde_json::to_vec(&json!({
        "id": 0,
        "method": "item/tool/call",
        "params": {
            "arguments": {"Limit": 3},
            "callId": "call-dynamic-1",
            "namespace": null,
            "threadId": "thread-1",
            "tool": "inventory_count",
            "turnId": "turn-dynamic-1"
        }
    }))
    .expect("request should encode");
    let call = match guard
        .accept(&request)
        .expect("exact call should be admitted")
    {
        AiCodexAppServerInbound::DynamicToolCall {
            request_id,
            thread_id,
            turn_id,
            call,
        } => {
            assert_eq!(request_id, 0);
            assert_eq!(thread_id, "thread-1");
            assert_eq!(turn_id, "turn-dynamic-1");
            call
        }
        _ => panic!("unexpected protocol value"),
    };
    let result =
        ProviderDynamicToolResult::new(&call, json!({"count": 3})).expect("result should validate");
    let response = String::from_utf8(
        guard
            .dynamic_tool_response(0, &result)
            .expect("exact response should encode"),
    )
    .expect("response should be UTF-8");
    assert!(response.contains("\"success\":true"));
    assert!(response.contains("\\\"count\\\":3"));
    let completed = lifecycle_notification(
        "item/completed",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "contentItems": [{"type": "inputText", "text": "{\"count\":3}"}],
                "durationMs": 2,
                "id": "call-dynamic-1",
                "namespace": null,
                "status": "completed",
                "success": true,
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "completedAtMs": 3,
            "threadId": "thread-1",
            "turnId": "turn-dynamic-1"
        }),
    );
    assert!(matches!(
        guard.accept(&completed),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: true,
            ..
        })
    ));
    assert!(matches!(
        guard.dynamic_tool_response(0, &result),
        Err(ProviderError::Rejected)
    ));

    let unknown = serde_json::to_vec(&json!({
        "id": 42,
        "method": "item/tool/call",
        "params": {
            "arguments": {},
            "callId": "call-2",
            "namespace": null,
            "threadId": "thread-1",
            "tool": "unregistered",
            "turnId": "turn-dynamic-1"
        }
    }))
    .expect("request should encode");
    assert!(matches!(
        guard.accept(&unknown),
        Err(ProviderError::Rejected)
    ));

    let swapped_thread = serde_json::to_vec(&json!({
        "id": 43,
        "method": "item/tool/call",
        "params": {
            "arguments": {"Limit": 3},
            "callId": "call-dynamic-2",
            "namespace": null,
            "threadId": "thread-other",
            "tool": "inventory_count",
            "turnId": "turn-dynamic-1"
        }
    }))
    .expect("request should encode");
    assert!(matches!(
        guard.accept(&swapped_thread),
        Err(ProviderError::Rejected)
    ));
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

#[test]
fn detached_cleanup_deletes_exact_cursor_without_resuming_it_first() {
    let cursor = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        "thread-retained-detached-cleanup",
    )
    .expect("retained cursor should validate");
    let mut cleanup_guard = initialized_protocol_actor();

    let delete = String::from_utf8(
        cleanup_guard
            .delete_thread(&cursor)
            .expect("detached cleanup should encode the exact cursor"),
    )
    .expect("frame should be UTF-8");
    assert!(delete.contains("\"method\":\"thread/delete\""));
    assert!(delete.contains("\"threadId\":\"thread-retained-detached-cleanup\""));

    cleanup_guard
        .accept(br#"{"id":2,"result":{}}"#)
        .expect("correlated detached delete response should prove completion");
    assert!(matches!(
        cleanup_guard.delete_thread(&cursor),
        Err(ProviderError::Rejected)
    ));

    let mut malformed_response = initialized_protocol_actor();
    malformed_response
        .delete_thread(&cursor)
        .expect("detached cleanup should encode the exact cursor");
    assert!(matches!(
        malformed_response.accept(br#"{"id":2,"result":{"deleted":true}}"#),
        Err(ProviderError::Rejected)
    ));

    let mut bound_to_another_thread = initialized_protocol_actor();
    bound_to_another_thread
        .start_fresh_thread(&turn())
        .expect("thread start should encode");
    bound_to_another_thread
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-other"}}}"#)
        .expect("thread response should bind");
    bound_to_another_thread
        .accept(&thread_started_notification("thread-other"))
        .expect("thread notification should bind");
    assert!(matches!(
        bound_to_another_thread.delete_thread(&cursor),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn detached_cleanup_never_interprets_invalid_request_as_absence() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-absent")
            .unwrap();
    for message in [
        "no rollout found",
        "invalid request",
        "secret provider payload",
    ] {
        let mut actor = initialized_protocol_actor();
        actor.delete_thread(&cursor).unwrap();
        let frame = serde_json::to_vec(&json!({
            "id": 2, "error": {"code": -32600, "message": message},
        }))
        .unwrap();
        assert!(actor.accept(&frame).is_err());
        // The failed actor is discarded. A fresh actor must prove absence;
        // an arbitrary error in that scan must also remain fail-closed.
        let mut confirmation = initialized_protocol_actor();
        confirmation
            .begin_thread_absence_confirmation(&cursor)
            .unwrap();
        assert!(confirmation.accept(&frame).is_err());
    }
}

fn absence_scan_outcome(result: Value) -> Result<AiCodexAppServerInbound, ProviderError> {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-absent")
            .unwrap();
    let mut actor = initialized_protocol_actor();
    actor.begin_thread_absence_confirmation(&cursor).unwrap();
    actor.accept(&serde_json::to_vec(&json!({"id": 2, "result": result})).unwrap())
}

#[test]
fn absence_scan_admits_the_read_states_real_peers_send() {
    // Real 0.165.0 and 0.166.0 pages carry `readStates`, which the generated
    // schema omits. Refusing it made every absence scan fail on a real peer.
    let read_state = json!({
        "firstUnread": {"turnId": "turn-1", "type": "provider read-marker text"},
        "revision": "1",
    });
    for page in [
        json!({"backwardsCursor": null, "data": [], "nextCursor": null, "readStates": {}}),
        json!({
            "data": [{"id": "another-thread", "turns": []}],
            "nextCursor": null,
            "readStates": {"another-thread": read_state},
        }),
    ] {
        let inbound = absence_scan_outcome(page).expect("a real page should validate");
        assert!(matches!(
            inbound,
            AiCodexAppServerInbound::ThreadAbsenceScanContinue
        ));
        assert!(!format!("{inbound:?}").contains("read-marker"));
    }
}

#[test]
fn absence_scan_keeps_read_states_strict_and_never_proves_absence_from_them() {
    let entry = json!({"revision": "1"});
    let too_many = (0..=THREAD_STATE_INDEX_PAGE_SIZE)
        .map(|index| (format!("thread-{index}"), entry.clone()))
        .collect::<serde_json::Map<_, _>>();
    for read_states in [
        json!([]),
        json!("text"),
        json!(null),
        json!({"": entry}),
        json!({"thread\u{7}control": entry}),
        json!({"another-thread": "not an object"}),
        Value::Object(too_many),
    ] {
        assert!(
            absence_scan_outcome(
                json!({"data": [], "nextCursor": null, "readStates": read_states})
            )
            .is_err(),
            "{read_states} should be refused"
        );
    }
    assert!(
        absence_scan_outcome(json!({"data": [], "nextCursor": null, "other": {}})).is_err(),
        "unknown page keys stay refused"
    );
    // A read state naming the target means the peer still knows the thread.
    assert!(matches!(
        absence_scan_outcome(json!({
            "data": [],
            "nextCursor": null,
            "readStates": {"thread-retained-absent": entry},
        })),
        Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent)
    ));
}

#[test]
fn detached_cleanup_confirms_absence_only_after_both_state_index_partitions() {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-absent")
            .expect("retained cursor should validate");
    let mut actor = initialized_protocol_actor();

    let first = serde_json::from_slice::<Value>(
        &actor
            .begin_thread_absence_confirmation(&cursor)
            .expect("absence scan should start"),
    )
    .expect("first scan frame should be JSON");
    assert_eq!(first["method"], "thread/list");
    assert_eq!(first["params"]["archived"], false);
    assert_eq!(first["params"]["limit"], THREAD_STATE_INDEX_PAGE_SIZE);
    assert_eq!(first["params"]["sortDirection"], "desc");
    assert_eq!(first["params"]["sortKey"], "created_at");
    assert_eq!(
        first["params"]["sourceKinds"],
        json!(ALL_THREAD_SOURCE_KINDS)
    );
    assert_eq!(first["params"]["useStateDbOnly"], true);
    assert!(first["params"].get("cursor").is_none());

    let first_page = serde_json::to_vec(&json!({
        "id": 2,
        "result": {
            "backwardsCursor": "previous-page",
            "data": [{
                "id": "another-thread",
                "preview": "provider content must be discarded",
                "turns": [],
            }],
            "nextCursor": "next-page",
        }
    }))
    .expect("page should encode");
    let inbound = actor
        .accept(&first_page)
        .expect("first page should validate");
    assert!(matches!(
        inbound,
        AiCodexAppServerInbound::ThreadAbsenceScanContinue
    ));
    assert!(!format!("{inbound:?}").contains("provider content"));

    let second = serde_json::from_slice::<Value>(
        &actor
            .continue_thread_absence_confirmation()
            .expect("next active page should encode"),
    )
    .expect("second scan frame should be JSON");
    assert_eq!(second["params"]["archived"], false);
    assert_eq!(second["params"]["cursor"], "next-page");
    assert!(matches!(
        actor.accept(br#"{"id":3,"result":{"data":[],"nextCursor":null}}"#),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));

    let archived = serde_json::from_slice::<Value>(
        &actor
            .continue_thread_absence_confirmation()
            .expect("archived partition should encode"),
    )
    .expect("archived frame should be JSON");
    assert_eq!(archived["params"]["archived"], true);
    assert!(archived["params"].get("cursor").is_none());
    assert!(matches!(
        actor.accept(br#"{"id":4,"result":{"data":[],"nextCursor":null}}"#),
        Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed)
    ));
    assert!(matches!(
        actor.continue_thread_absence_confirmation(),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn detached_cleanup_state_index_scan_fails_closed_on_presence_or_bad_pagination() {
    let cursor = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        "thread-retained-present",
    )
    .expect("retained cursor should validate");
    let mut present = initialized_protocol_actor();
    present
        .begin_thread_absence_confirmation(&cursor)
        .expect("presence scan should start");
    assert!(matches!(
        present.accept(
            br#"{"id":2,"result":{"data":[{"id":"thread-retained-present","preview":"secret","turns":[]}]}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent)
    ));

    let mut turns = initialized_protocol_actor();
    turns
        .begin_thread_absence_confirmation(&cursor)
        .expect("turn-content scan should start");
    assert!(matches!(
        turns.accept(br#"{"id":2,"result":{"data":[{"id":"other","turns":[{"id":"turn-1"}]}]}}"#,),
        Err(ProviderError::Rejected)
    ));

    let mut repeated = initialized_protocol_actor();
    repeated
        .begin_thread_absence_confirmation(&cursor)
        .expect("pagination scan should start");
    assert!(matches!(
        repeated.accept(
            br#"{"id":2,"result":{"data":[{"id":"other","turns":[]}],"nextCursor":"repeat"}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));
    repeated
        .continue_thread_absence_confirmation()
        .expect("first repeated cursor use should encode");
    assert!(matches!(
        repeated.accept(
            br#"{"id":3,"result":{"data":[{"id":"other-2","turns":[]}],"nextCursor":"repeat"}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));
    assert!(matches!(
        repeated.continue_thread_absence_confirmation(),
        Err(ProviderError::Rejected)
    ));

    let mut empty_page_cursor = initialized_protocol_actor();
    empty_page_cursor
        .begin_thread_absence_confirmation(&cursor)
        .expect("empty-page scan should start");
    assert!(matches!(
        empty_page_cursor.accept(br#"{"id":2,"result":{"data":[],"nextCursor":"impossible"}}"#),
        Err(ProviderError::Rejected)
    ));

    let mut exhausted = initialized_protocol_actor();
    exhausted
        .begin_thread_absence_confirmation(&cursor)
        .expect("bounded scan should start");
    assert!(matches!(
        exhausted.accept(
            br#"{"id":2,"result":{"data":[{"id":"other","turns":[]}],"nextCursor":"bounded"}}"#,
        ),
        Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue)
    ));
    exhausted
        .thread_absence_scan
        .as_mut()
        .expect("scan should remain active")
        .pages = MAXIMUM_THREAD_STATE_INDEX_PAGES;
    assert!(matches!(
        exhausted.continue_thread_absence_confirmation(),
        Err(ProviderError::Rejected)
    ));
}
