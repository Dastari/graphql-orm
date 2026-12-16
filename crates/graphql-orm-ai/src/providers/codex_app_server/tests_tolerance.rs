//! Unknown protocol content: what is dropped and what is still refused.

use serde_json::{Value, json};

use super::AiCodexAppServerInbound;
use super::tests::{
    active_protocol_actor, initialized_protocol_actor, lifecycle_notification,
    token_usage_notification, turn_completed_notification,
};
use crate::providers::harness_tolerance::MAXIMUM_UNKNOWN_NOTIFICATIONS;

const CANARY: &str = "peer-canary";

fn with_field(frame: &[u8], pointer: &str, name: &str, value: Value) -> Vec<u8> {
    let mut frame: Value = serde_json::from_slice(frame).expect("test frame should decode");
    frame
        .pointer_mut(pointer)
        .and_then(Value::as_object_mut)
        .expect("test frame should have the object")
        .insert(name.to_owned(), value);
    serde_json::to_vec(&frame).expect("test frame should encode")
}

fn usage() -> Vec<u8> {
    token_usage_notification("thread-1", "turn-1")
}

#[test]
fn unknown_informational_fields_are_dropped_and_never_reach_the_host() {
    for pointer in [
        "",
        "/params",
        "/params/tokenUsage",
        "/params/tokenUsage/last",
    ] {
        let plain = active_protocol_actor()
            .accept(&usage())
            .expect("reviewed usage should pass");
        let extended = active_protocol_actor()
            .accept(&with_field(
                &usage(),
                pointer,
                "displayLabel",
                json!({"title": CANARY}),
            ))
            .unwrap_or_else(|_| panic!("{pointer} should tolerate a label"));
        assert_eq!(extended, plain, "{pointer}");
    }
    // A response may gain the same kind of field.
    let mut actor = initialized_protocol_actor();
    actor
        .start_fresh_thread(&super::tests::turn())
        .expect("thread start should encode");
    let inbound = actor
        .accept(
            br#"{"id":2,"servedBy":"peer-canary","result":{"thread":{"id":"thread-1"},"displayLabel":"peer-canary"}}"#,
        )
        .expect("a labelled response should bind");
    assert!(!format!("{inbound:?}").contains(CANARY));
}

#[test]
fn unknown_fields_with_an_effect_or_a_meaning_are_refused_without_their_content() {
    for pointer in [
        "",
        "/params",
        "/params/tokenUsage",
        "/params/tokenUsage/last",
    ] {
        for name in [
            "toolCall",
            "approvalRequired",
            "executedCommand",
            "reroutedModel",
            "costUsd",
            "parentThreadId",
            "rawOutput",
        ] {
            let mut actor = active_protocol_actor();
            let error = actor
                .accept(&with_field(&usage(), pointer, name, json!(CANARY)))
                .expect_err("an effect must not be dropped");
            assert!(!format!("{error:?} {error}").contains(CANARY));
            assert!(!format!("{error:?} {error}").contains(name));
        }
    }
    for name in ["result", "error", "id"] {
        assert!(
            active_protocol_actor()
                .accept(&with_field(&usage(), "", name, Value::Null))
                .is_err(),
            "{name} makes it another message"
        );
    }
}

#[test]
fn an_added_usage_counter_is_refused_even_inside_the_known_total() {
    let counter = |total: i64| {
        let frame = [
            "/params/tokenUsage/last/totalTokens",
            "/params/tokenUsage/total/totalTokens",
        ]
        .into_iter()
        .fold(
            serde_json::from_slice::<Value>(&usage()).expect("usage should decode"),
            |mut frame, pointer| {
                let (parent, _) = pointer.rsplit_once('/').expect("pointer has a parent");
                let parts = ["inputTokens", "outputTokens"].map(|part| {
                    frame
                        .pointer(&format!("{parent}/{part}"))
                        .and_then(Value::as_i64)
                        .expect("usage has its parts")
                });
                *frame.pointer_mut(pointer).expect("usage has a total") =
                    json!(parts[0] + parts[1] + total);
                frame.pointer_mut(parent).expect("usage has a breakdown")["longCacheTokens"] =
                    json!(1);
                frame
            },
        );
        active_protocol_actor().accept(&serde_json::to_vec(&frame).expect("usage should encode"))
    };
    // Nothing proves that the total holds an unknown counter, so it is never
    // dropped, whatever the total says.
    assert!(counter(0).is_err());
    assert!(counter(1).is_err());
}

#[test]
fn unknown_informational_notifications_are_dropped_within_a_limit() {
    let name = lifecycle_notification(
        "thread/name/updated",
        json!({"threadId": "thread-1", "name": CANARY}),
    );
    let mut actor = active_protocol_actor();
    for _ in 0..MAXIMUM_UNKNOWN_NOTIFICATIONS {
        assert_eq!(
            actor.accept(&name).expect("a display name changes nothing"),
            AiCodexAppServerInbound::IgnoredNotification
        );
    }
    assert!(!format!("{actor:?}").contains(CANARY));
    assert!(actor.accept(&name).is_err(), "a flood ends the run");

    // The turn still settles as without them.
    let mut actor = active_protocol_actor();
    actor.accept(&name).expect("a display name changes nothing");
    actor.accept(&usage()).expect("usage should pass");
    actor
        .accept(&turn_completed_notification("thread-1", "turn-1"))
        .expect("turn should complete");
}

#[test]
fn unknown_notifications_with_a_possible_effect_are_refused() {
    let params = json!({"threadId": "thread-1"});
    for method in [
        "item/future/updated",
        "turn/future",
        "thread/tool/updated",
        "approval/updated",
        "permissions/updated",
        "command/updated",
        "mcpServer/updated",
        "model/updated",
        "thread/compacted",
        "thread/closed",
        "thread/futureStarted",
        "error",
        // Known, and opted out of at initialization.
        "thread/settings/updated",
    ] {
        assert!(
            active_protocol_actor()
                .accept(&lifecycle_notification(method, params.clone()))
                .is_err(),
            "{method}"
        );
    }
    for params in [
        json!({"threadId": "thread-other"}),
        json!({"threadId": 1}),
        json!({"threadId": "thread-1", "turnId": "turn-1"}),
        json!({"threadId": "thread-1", "toolName": "x"}),
        json!({"threadId": "thread-1", "status": "waitingOnApproval"}),
        json!({"threadId": "thread-1", "name": "x".repeat(8 * 1024)}),
        json!([]),
        Value::Null,
    ] {
        assert!(
            active_protocol_actor()
                .accept(&lifecycle_notification(
                    "thread/name/updated",
                    params.clone()
                ))
                .is_err(),
            "{params}"
        );
    }
}

#[test]
fn unknown_requests_are_refused_whatever_they_are_called() {
    for method in ["thread/name/updated", "display/label", "item/tool/future"] {
        for id in [json!(7), json!("request-7")] {
            let frame = json!({
                "id": id,
                "method": method,
                "params": {"threadId": "thread-1"},
            });
            assert!(
                active_protocol_actor()
                    .accept(&serde_json::to_vec(&frame).expect("request should encode"))
                    .is_err(),
                "{method}"
            );
        }
    }
}

#[test]
fn nothing_unknown_is_dropped_before_initialization() {
    let mut actor =
        super::AiCodexAppServerProtocolActor::new(64 * 1024).expect("test actor should validate");
    assert!(
        actor
            .accept(&lifecycle_notification("display/label", json!({})))
            .is_err()
    );
}

#[test]
fn output_outcome_and_reference_names_are_refused() {
    let mut dropped = Vec::new();
    for frame in [
        // Model output under a notification name outside the word lists.
        json!({"method":"assistant/delta","params":{"threadId":"thread-1","delta":CANARY}}),
        json!({"method":"message/text","params":{"threadId":"thread-1","text":CANARY}}),
        // Another conversation under a binding name outside the list.
        json!({"method":"display/label","params":{"conversationId":"other-thread","label":"x"}}),
    ] {
        let bytes = serde_json::to_vec(&frame).expect("frame");
        if active_protocol_actor().accept(&bytes).is_ok() {
            dropped.push(frame.to_string());
        }
    }
    // Unknown fields of a known notification.
    for (name, value) in [
        ("outcome", json!("failed")),
        ("decision", json!("approved")),
        ("priceUsd", json!(3)),
        ("conversationId", json!("other-thread")),
        ("finishReason", json!("content_filter")),
        ("filters", json!(["a"])),
        ("status", json!("rate_limited")),
        ("status", json!("ratelimited")),
        ("severity", json!("fatal")),
        ("statusV2", json!("failed")),
    ] {
        if active_protocol_actor()
            .accept(&with_field(&usage(), "/params", name, value.clone()))
            .is_ok()
        {
            dropped.push(format!("usage.params.{name}={value}"));
        }
    }
    assert!(dropped.is_empty(), "silently dropped: {dropped:#?}");

    // Benign discriminator values stay accepted on realistic frames.
    for (name, value) in [
        ("finishReason", json!("length")),
        ("mimeType", json!("text/plain")),
        ("status", json!("thinking")),
        ("statusV2", json!("active")),
    ] {
        assert!(
            active_protocol_actor()
                .accept(&with_field(&usage(), "/params", name, value.clone()))
                .is_ok(),
            "benign usage.params.{name}={value} should stay accepted"
        );
    }
}
