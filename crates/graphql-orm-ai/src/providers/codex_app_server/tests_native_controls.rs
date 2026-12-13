//! Native approval and `sleep` item protocol tests.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};

use super::constants::{MAXIMUM_FRAME_BYTES, MAXIMUM_TEXT_BLOCKS};
use super::tests::{
    Counters, actor_after_native_control_replies, binding, dynamic_model_request,
    lifecycle_notification, pool, registration, sleep_notification, token_usage_notification,
    turn_completed_notification,
};
use super::{AiCodexAppServerInbound, AiCodexAppServerTurnInput};
use crate::{
    AiProviderFailureCategory, ModelInputBlock, ProviderError, ProviderEvent, ProviderEventStream,
};

#[test]
fn native_approval_control_wire_replies_allow_only_normal_settlement() {
    let (mut actor, thread) = actor_after_native_control_replies();
    for (method, timestamp) in [
        ("item/started", "startedAtMs"),
        ("item/completed", "completedAtMs"),
    ] {
        let mut params = json!({"threadId":thread,"turnId":"turn-controls",
            "item":{"id":"pending-message","type":"agentMessage","text":"Awaiting approval."}});
        params[timestamp] = json!(3);
        actor
            .accept(&lifecycle_notification(method, params))
            .unwrap();
    }
    actor
        .accept(&token_usage_notification(&thread, "turn-controls"))
        .unwrap();
    actor
        .accept(&turn_completed_notification(&thread, "turn-controls"))
        .unwrap();
    assert!(actor.active_turn_id.is_none());
}

#[test]
fn native_sleep_after_approval_receipt_allows_settlement_without_execution() {
    let (mut actor, thread) = actor_after_native_control_replies();
    for method in ["item/started", "item/completed"] {
        assert!(matches!(
            actor
                .accept(&sleep_notification(&thread, method, json!(1000)))
                .unwrap(),
            AiCodexAppServerInbound::Notification { .. }
        ));
    }
    actor
        .accept(&token_usage_notification(&thread, "turn-controls"))
        .unwrap();
    actor
        .accept(&turn_completed_notification(&thread, "turn-controls"))
        .unwrap();
    assert!(actor.active_turn_id.is_none());
    assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
    assert!(actor.pending_dynamic_requests.is_empty());
}

#[test]
fn native_sleep_rejects_malformed_duration_and_extra_payloads() {
    for duration in [
        Value::Null,
        json!(-1),
        json!(1.5),
        json!("1000"),
        json!({}),
        json!(1e30),
    ] {
        let (mut actor, thread) = actor_after_native_control_replies();
        assert!(
            actor
                .accept(&sleep_notification(&thread, "item/started", duration))
                .is_err()
        );
        assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
    }
    for extra in ["command", "content", "arguments", "tool"] {
        let (mut actor, thread) = actor_after_native_control_replies();
        let mut frame: Value =
            serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                .unwrap();
        frame["params"]["item"][extra] = json!("must-not-cross-boundary");
        assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
    }
}

#[test]
fn native_sleep_requires_exact_turn_timestamp_and_matching_completion() {
    for path in [
        "/params/threadId",
        "/params/turnId",
        "/params/startedAtMs",
        "/params/item/id",
    ] {
        let (mut actor, thread) = actor_after_native_control_replies();
        let mut frame: Value =
            serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000)))
                .unwrap();
        *frame.pointer_mut(path).unwrap() = if path.ends_with("startedAtMs") {
            json!(0)
        } else if path.ends_with("item/id") {
            json!("")
        } else {
            json!("wrong-correlation")
        };
        assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
    }
    let (mut actor, thread) = actor_after_native_control_replies();
    assert!(
        actor
            .accept(&sleep_notification(&thread, "item/completed", json!(1000)))
            .is_err()
    );
    let start = sleep_notification(&thread, "item/started", json!(1000));
    actor.accept(&start).unwrap();
    assert!(actor.accept(&start).is_err());
    // The documented metadata may differ at completion; only item/turn
    // identity binds the lifecycle, never a model-authored duration.
    actor
        .accept(&sleep_notification(&thread, "item/completed", json!(2000)))
        .unwrap();
    assert!(
        actor
            .accept(&sleep_notification(&thread, "item/completed", json!(1000)))
            .is_err()
    );
    assert!(actor.accept(&start).is_err());
}

#[test]
fn native_sleep_retains_frame_and_lifecycle_bounds_and_no_server_requests() {
    let (mut actor, thread) = actor_after_native_control_replies();
    let frame = sleep_notification(&thread, "item/started", json!(1000));
    actor.maximum_frame_bytes = frame.len() - 1;
    assert!(actor.accept(&frame).is_err());
    actor.maximum_frame_bytes = MAXIMUM_FRAME_BYTES;
    actor.accepted_item_lifecycle_starts = MAXIMUM_TEXT_BLOCKS;
    assert!(actor.accept(&frame).is_err());
    let (mut actor, thread) = actor_after_native_control_replies();
    let mut frame: Value =
        serde_json::from_slice(&sleep_notification(&thread, "item/started", json!(1000))).unwrap();
    frame["id"] = json!(900);
    assert!(actor.accept(&serde_json::to_vec(&frame).unwrap()).is_err());
}

#[tokio::test]
async fn native_sleep_notification_cannot_extend_absolute_turn_deadline() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let entry = pool.entry(binding, registration("1.0.0")).await.unwrap();
    entry.turn_active.store(true, Ordering::Release);
    let (mut actor, thread) = actor_after_native_control_replies();
    let source: ProviderEventStream = Box::pin(async_stream::try_stream! {
        actor.accept(&sleep_notification(&thread, "item/started", json!(u64::MAX)))?;
        // Real process adapters ignore the validated display notification
        // and remain pending until provider output or the outer deadline.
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
    // The yielded error stream still owns its guard until the caller drops
    // it; final kill-on-drop follows the ordinary adapter lifetime.
    drop(guarded);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
}

#[test]
fn native_sleep_does_not_grant_completion_or_block_exact_interruption() {
    let (mut actor, thread) = actor_after_native_control_replies();
    // The schema's full u64 metadata range does not extend the external
    // absolute turn deadline or cause a host-side sleep.
    actor
        .accept(&sleep_notification(
            &thread,
            "item/started",
            json!(u64::MAX),
        ))
        .unwrap();
    assert!(
        actor
            .accept(&turn_completed_notification(&thread, "turn-controls"))
            .is_err()
    );
    let interrupted: Value =
        serde_json::from_slice(&actor.interrupt_turn(&thread, "turn-controls").unwrap()).unwrap();
    assert_eq!(interrupted["method"], "turn/interrupt");
    assert_eq!(interrupted["params"]["turnId"], "turn-controls");
    let mut finished: Value =
        serde_json::from_slice(&turn_completed_notification(&thread, "turn-controls")).unwrap();
    finished["params"]["turn"]["status"] = json!("interrupted");
    actor
        .accept(&serde_json::to_vec(&finished).unwrap())
        .unwrap();
    assert!(actor.active_turn_id.is_none());
    assert!(!actor.started_items.values().any(|kind| kind == "sleep"));
}

#[test]
fn native_approval_control_wire_reply_does_not_admit_unreviewed_items() {
    // Names are from installed Codex 0.156.1's generated ThreadItem schema.
    // Schema presence alone never grants these native capabilities.
    for kind in [
        "hookPrompt",
        "functionCallOutput",
        "subAgentActivity",
        "imageView",
        "imageGeneration",
        "enteredReviewMode",
        "exitedReviewMode",
        "unknownCanary",
    ] {
        let (mut actor, thread) = actor_after_native_control_replies();
        assert!(
            actor
                .accept(&lifecycle_notification(
                    "item/started",
                    json!({
                        "threadId":thread,"turnId":"turn-controls","startedAtMs":3,
                        "item":{"id":"unreviewed","type":kind}
                    })
                ))
                .is_err(),
            "unreviewed item {kind} must remain rejected after a no-effect reply"
        );
        assert!(actor.active_turn_id.is_some());
    }
}

#[test]
fn native_approved_outcome_continues_as_new_json_input_without_duplicate_callback() {
    let value = json!({"formatVersion":1,"kind":"FrameworkApprovedToolOutcome","toolCallId":uuid::Uuid::new_v4(),"providerCallId":"consumed-call","toolId":"records.update","state":"completed","output":{"changed":true}});
    let mut request = dynamic_model_request();
    request.continuation = Some(crate::ModelContinuation::ProviderResponse {
        response_id: "settled-turn".to_owned(),
    });
    request.input = vec![ModelInputBlock::Json {
        value: value.clone(),
    }];
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(request.clone()).unwrap();
    assert_eq!(input.input(), &[value.to_string()]);
    request.input = vec![ModelInputBlock::ToolResult {
        call_id: "consumed-call".to_owned(),
        tool_id: "records.update".to_owned(),
        output: json!({"changed":true}),
    }];
    assert!(AiCodexAppServerTurnInput::try_from_dynamic_request(request.clone()).is_err());
    request.input = vec![ModelInputBlock::Json {
        value: json!({"kind":"FrameworkApprovedToolOutcome","output":{"changed":true}}),
    }];
    assert!(AiCodexAppServerTurnInput::try_from_dynamic_request(request).is_err());
}
