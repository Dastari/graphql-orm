//! Ignored read-state notification tests.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};

use super::protocol_types::ThreadAbsenceScanState;
use super::provider::codex_dispatch_outcome;
use super::tests::{
    Counters, active_protocol_actor, binding, deleting_protocol_actor, initialized_protocol_actor,
    lifecycle_notification, pool, registration, token_usage_notification,
    turn_completed_notification,
};
use super::{AiCodexAppServerInbound, AiCodexAppServerProtocolActor};
use crate::{
    AiProviderDispatchOutcome, AiProviderFailureCategory, ProviderError, ProviderEvent,
    ProviderEventStream,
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
        "thread/readState/failed",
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
        codex_dispatch_outcome(Err(ProviderError::Rejected.into())),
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
    let outcome = tokio::time::timeout(Duration::from_secs(10), guarded.next())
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
