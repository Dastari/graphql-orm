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

#[test]
fn without_a_known_session_an_unknown_notification_naming_one_is_refused() {
    let label = |session: &str| {
        json!({
            "jsonrpc": "2.0",
            "method": "_x.ai/label/update",
            "params": {"sessionId": session, "label": "x"},
        })
    };
    let display = |session: &str| {
        let mut frame = update(
            "session/update",
            json!({"sessionUpdate": "display_label", "label": "x"}),
        );
        frame["params"]["sessionId"] = json!(session);
        frame
    };
    let during_setup = |frame: &Value, session: Option<&str>| {
        AiGrokAcpWireProcess::notification(frame, session, true, &mut ToolNotifications::default())
    };
    // A call without a session, such as `session/new`, has nothing to
    // compare a session with.
    for frame in [label("another-session"), display("another-session")] {
        assert!(during_setup(&frame, None).is_err(), "{frame}");
    }
    // A session-scoped call, such as `session/resume`, compares it.
    for frame in [label("another-session"), display("another-session")] {
        assert!(
            matches!(
                during_setup(&frame, Some("session-1")),
                Err(ProviderError::Classified(Failure::ProtocolSessionMismatch))
            ),
            "{frame}"
        );
    }
    for frame in [label("session-1"), display("session-1")] {
        assert!(
            matches!(during_setup(&frame, Some("session-1")), Ok(None)),
            "{frame}"
        );
    }
    // Without a session field, nothing binds the notification.
    let unbound =
        json!({"jsonrpc": "2.0", "method": "_x.ai/label/update", "params": {"label": "x"}});
    assert!(matches!(during_setup(&unbound, None), Ok(None)));
}

/// The same rule through `rpc`, which takes the session from the call's own
/// `sessionId` parameter.
#[tokio::test]
async fn setup_calls_compare_the_session_they_were_called_for() {
    use super::tests_support::{config, fixture, initialization, response};
    use crate::AiProviderSessionCursor;
    use crate::providers::grok_acp_provider::AiGrokAcpRunProcess;

    let label = |session: &str| {
        json!({
            "jsonrpc": "2.0",
            "method": "_x.ai/label/update",
            "params": {"sessionId": session, "label": "x"},
        })
    };
    let resume = |notification: Value| async move {
        let mut reads = initialization();
        reads.extend([notification, response(3, config())]);
        let (process, _wire) = fixture(reads);
        let cursor =
            AiProviderSessionCursor::new(process.registration.cursor_kind(), "session-1").unwrap();
        process.resume_session(&cursor).await
    };
    // `session/resume` names `session-1`: its own informational notification
    // is dropped, another session's is refused.
    assert!(resume(label("session-1")).await.is_ok());
    assert!(matches!(
        resume(label("another-session")).await,
        Err(ProviderError::Classified(Failure::ProtocolSessionMismatch))
    ));
    // `initialize` names no session, so a notification that names one is
    // refused.
    let mut reads = initialization();
    reads.insert(0, label("session-1"));
    let (process, _wire) = fixture(reads);
    let cursor =
        AiProviderSessionCursor::new(process.registration.cursor_kind(), "session-1").unwrap();
    assert!(matches!(
        process.resume_session(&cursor).await,
        Err(ProviderError::Classified(
            Failure::ProtocolUnknownNotification
        ))
    ));
}
