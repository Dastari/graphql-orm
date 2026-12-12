//! Control notification, warning and usage protocol tests.

use serde_json::{Value, json};

use super::constants::{
    DEPRECATION_NOTICE, MAXIMUM_IDENTIFIER_BYTES, MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW,
    MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES, MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW,
    REMOTE_CONTROL_STATUS_CHANGED, RUNTIME_WARNING, THREAD_TOKEN_USAGE_UPDATED,
};
use super::protocol_types::ThreadLifecyclePhase;
use super::tests::{
    active_protocol_actor, initialized_protocol_actor, lifecycle_notification,
    thread_started_notification, token_usage_notification, trusted_bootstrap, turn,
    turn_completed_notification, turn_started_notification,
};
use super::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerInbound, AiCodexAppServerProtocolActor,
};
use crate::{ModelReasoningEffort, ProviderError};

fn remote_control_status(status: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "method": REMOTE_CONTROL_STATUS_CHANGED,
        "params": {
            "status": status,
            "serverName": "development",
            "installationId": "84b5c758-086b-41ec-832e-3cfb72779186",
            "environmentId": null,
        },
        "emittedAtMs": 1_786_484_733_704_u64,
    }))
    .expect("status notification should encode")
}

fn lifecycle_notification_without_timestamp(method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "method": method,
        "params": params,
    }))
    .expect("timestamp-free lifecycle notification should encode")
}

fn runtime_warning_notification(thread_id: Option<&str>, message: &str) -> Vec<u8> {
    let params = thread_id.map_or_else(
        || json!({"message": message}),
        |thread_id| json!({"threadId": thread_id, "message": message}),
    );
    lifecycle_notification(RUNTIME_WARNING, params)
}

fn runtime_warning_without_timestamp(thread_id: Option<&str>, message: &str) -> Vec<u8> {
    let params = thread_id.map_or_else(
        || json!({"message": message}),
        |thread_id| json!({"threadId": thread_id, "message": message}),
    );
    lifecycle_notification_without_timestamp(RUNTIME_WARNING, params)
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
