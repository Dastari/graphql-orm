//! Unknown protocol content: what is dropped and what is still refused.

use serde_json::{Value, json};

use super::notifications::ToolNotifications;
use super::process::AiGrokAcpWireProcess;
use crate::providers::harness_tolerance::MAXIMUM_UNKNOWN_NOTIFICATIONS;
use crate::{AiProviderFailureCategory as Failure, ProviderError};

fn notify(frame: &Value) -> Result<Option<String>, ProviderError> {
    AiGrokAcpWireProcess::notification(
        frame,
        Some("session-1"),
        false,
        &mut ToolNotifications::default(),
    )
}

fn update(method: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": {"sessionId": "session-1", "update": update},
    })
}

#[test]
fn unknown_informational_updates_and_notifications_are_dropped() {
    for frame in [
        update(
            "session/update",
            json!({"sessionUpdate": "display_label", "label": "run the tool"}),
        ),
        update(
            "_x.ai/session_notification",
            json!({"sessionUpdate": "display_label", "label": "x"}),
        ),
        json!({
            "jsonrpc": "2.0",
            "method": "_x.ai/tips/update",
            "params": {"sessionId": "session-1", "tips": ["edit the file"]},
        }),
    ] {
        assert!(matches!(notify(&frame), Ok(None)), "{frame}");
    }
}

#[test]
fn unknown_updates_and_notifications_with_a_possible_effect_are_refused() {
    let notification =
        |method: &str, params: Value| json!({"jsonrpc": "2.0", "method": method, "params": params});
    let mut with_result = notification("_x.ai/tips/update", json!({}));
    with_result["result"] = Value::Null;
    for frame in [
        update("session/update", json!({"sessionUpdate": "tool_future"})),
        update(
            "session/update",
            json!({"sessionUpdate": "permission_label"}),
        ),
        update("session/update", json!({"sessionUpdate": "turn_label"})),
        update(
            "session/update",
            json!({"sessionUpdate": "display_label", "rawOutput": "x"}),
        ),
        update(
            "session/update",
            json!({"sessionUpdate": "display_label", "_meta": {"x.ai/tool": {}}}),
        ),
        update(
            "_x.ai/session_notification",
            json!({"sessionUpdate": "background_future"}),
        ),
        update("session/update", json!({"label": "x"})),
        update(
            "session/update",
            json!({"sessionUpdate": "display_label", "sessionId": "session-2"}),
        ),
        notification("_x.ai/tips/update", json!({"sessionId": 2})),
        notification("_x.ai/command/update", json!({})),
        notification("_x.ai/hooks/update", json!({})),
        notification("_x.ai/tips/update", json!({"modelId": "x"})),
        notification("_x.ai/tips/update", json!({"tips": "x".repeat(8 * 1024)})),
        notification("_x.ai/tips/update", json!([])),
        with_result,
    ] {
        let error = notify(&frame).expect_err("an unknown effect must not be dropped");
        assert_eq!(
            error.safe_category(),
            Failure::ProtocolUnknownNotification,
            "{frame}"
        );
        assert!(!format!("{error:?} {error}").contains("future"));
    }
    // Another session, and a message that expects an answer.
    let mut other = update("session/update", json!({"sessionUpdate": "display_label"}));
    other["params"]["sessionId"] = json!("session-2");
    assert!(notify(&other).is_err());
    let mut request = notification("_x.ai/tips/update", json!({}));
    request["id"] = json!(1);
    assert!(notify(&request).is_err());
}

#[test]
fn dropped_notifications_are_limited() {
    let frame = update("session/update", json!({"sessionUpdate": "display_label"}));
    let mut state = ToolNotifications::default();
    for _ in 0..MAXIMUM_UNKNOWN_NOTIFICATIONS {
        AiGrokAcpWireProcess::notification(&frame, Some("session-1"), false, &mut state)
            .expect("a label changes nothing");
    }
    assert!(
        AiGrokAcpWireProcess::notification(&frame, Some("session-1"), false, &mut state).is_err()
    );
}
