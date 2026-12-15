//! Envelope, correlation and item fencing tests.

use serde_json::{Value, json};

use super::constants::MAXIMUM_TEXT_BLOCKS;
use super::tests::{
    active_protocol_actor, deleting_protocol_actor, dynamic_model_request,
    initialized_protocol_actor, lifecycle_notification, start_bound_dynamic_thread,
    start_bound_dynamic_turn, thread_started_notification, thread_status_notification, turn,
    turn_started_notification,
};
use super::{AiCodexAppServerInbound, AiCodexAppServerProtocolActor, AiCodexAppServerTurnInput};
use crate::ProviderError;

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
        br#"{"emittedAtMs":1,"method":"thread/started","params":{"thread":{"id":"thread-1"}},"approval":true}"#,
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
        unknown.accept(&lifecycle_notification("thread/unknownTool", json!({}))),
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
fn codex_projects_control_responses_and_preserves_live_assistant_output() {
    let mut initializing = AiCodexAppServerProtocolActor::new(64 * 1024).unwrap();
    initializing.initialize("test", "Test", "1.0.0").unwrap();
    let initialized = initializing
        .accept(br#"{"id":1,"result":{"userAgent":"test","extra":"prompt echo"}}"#)
        .unwrap();
    assert!(
        matches!(initialized, AiCodexAppServerInbound::Response { result, .. }
        if result == json!({}))
    );

    let mut actor = active_protocol_actor();
    let started = lifecycle_notification(
        "item/started",
        json!({"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1,
            "item": {"id": "assistant-1", "type": "agentMessage", "text": "",
                     "extra": "prompt echo"}, "extra": "prompt echo"}),
    );
    assert!(
        matches!(actor.accept(&started).unwrap(), AiCodexAppServerInbound::Notification { params, .. }
        if params == json!({"threadId": "thread-1", "turnId": "turn-1", "startedAtMs": 1,
            "item": {"id": "assistant-1", "type": "agentMessage", "text": ""}}))
    );
    let delta = lifecycle_notification(
        "item/agentMessage/delta",
        json!({"threadId": "thread-1", "turnId": "turn-1", "itemId": "assistant-1",
            "delta": "assistant answer", "extra": "prompt echo"}),
    );
    assert!(
        matches!(actor.accept(&delta).unwrap(), AiCodexAppServerInbound::Notification { params, .. }
        if params == json!({"threadId": "thread-1", "turnId": "turn-1", "itemId": "assistant-1",
            "delta": "assistant answer"}))
    );
}

#[test]
fn user_message_lifecycle_projects_only_metadata() {
    let mut actor = active_protocol_actor();
    for (method, timestamp_key) in [
        ("item/started", "startedAtMs"),
        ("item/completed", "completedAtMs"),
    ] {
        let frame = lifecycle_notification(
            method,
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                (timestamp_key): 1,
                "item": {"id": "user-1", "type": "userMessage",
                         "content": [{"type": "text", "text": "private reference data"}]},
                "extra": "private reference data",
            }),
        );
        let inbound = actor.accept(&frame).unwrap();
        let AiCodexAppServerInbound::Notification { params, .. } = inbound else {
            panic!("expected a projected lifecycle notification");
        };
        assert_eq!(
            params,
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                (timestamp_key): 1,
                "item": {"id": "user-1", "type": "userMessage"},
            })
        );
    }
}
