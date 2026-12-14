//! Nested item timing and reasoning lifecycle tests.

use serde_json::{Value, json};

use super::constants::{MAXIMUM_ITEM_TIMING_MS, MAXIMUM_TEXT_BLOCKS};
use super::protocol_items::validate_item_timing;
use super::tests::{
    active_protocol_actor, active_web_search_protocol_actor, actor_after_native_control_replies,
    dynamic_tool, initialized_protocol_actor, lifecycle_notification, model_request,
    sleep_notification, start_bound_dynamic_thread, start_bound_dynamic_turn,
};
use super::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerInbound, AiCodexAppServerProtocolActor,
    AiCodexAppServerTurnInput,
};
use crate::{ModelContinuationMode, ModelRequest, ModelWebSearchDomainPolicy, ProviderError};

fn reasoning_lifecycle_notification(
    method: &str,
    item_id: &str,
    content: Value,
    summary: Value,
) -> Vec<u8> {
    let timestamp_key = if method == "item/started" {
        "startedAtMs"
    } else {
        "completedAtMs"
    };
    let mut params = json!({
        "threadId": "thread-1",
        "turnId": "turn-1",
        "item": {
            "id": item_id,
            "type": "reasoning",
            "content": content,
            "summary": summary,
        },
    });
    params
        .as_object_mut()
        .expect("reasoning params should be an object")
        .insert(timestamp_key.to_owned(), json!(1));
    lifecycle_notification(method, params)
}

#[test]
fn protocol_admits_only_content_free_reasoning_item_lifecycle() {
    let mut actor = active_protocol_actor();
    let started = actor
        .accept(&reasoning_lifecycle_notification(
            "item/started",
            "reasoning-1",
            json!([]),
            json!([]),
        ))
        .expect("empty reasoning start should be admitted");
    assert_eq!(
        started,
        AiCodexAppServerInbound::ReasoningLifecycle { completed: false }
    );
    assert_eq!(
        format!("{started:?}"),
        "AiCodexAppServerInbound::ReasoningLifecycle { completed: false }"
    );
    let completed = actor
        .accept(&reasoning_lifecycle_notification(
            "item/completed",
            "reasoning-1",
            json!([]),
            json!([]),
        ))
        .expect("empty reasoning completion should be admitted");
    assert_eq!(
        completed,
        AiCodexAppServerInbound::ReasoningLifecycle { completed: true }
    );

    for (content, summary) in [
        (json!(["hidden reasoning"]), json!([])),
        (json!([]), json!(["unrequested summary"])),
        (json!({}), json!([])),
        (json!([]), json!({})),
    ] {
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&reasoning_lifecycle_notification(
                "item/started",
                "reasoning-1",
                content,
                summary,
            )),
            Err(ProviderError::Rejected)
        ));
    }

    let mut actor = active_protocol_actor();
    assert!(matches!(
        actor.accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {
                    "id": "reasoning-1",
                    "type": "reasoning",
                    "content": [],
                    "summary": [],
                    "rawContent": ["hidden reasoning"],
                },
            }),
        )),
        Err(ProviderError::Rejected)
    ));
}

fn reasoning_with_item_timing(
    method: &str,
    item_id: &str,
    started_at_ms: Option<Value>,
    completed_at_ms: Option<Value>,
) -> Vec<u8> {
    let mut frame: Value = serde_json::from_slice(&reasoning_lifecycle_notification(
        method,
        item_id,
        json!([]),
        json!([]),
    ))
    .expect("reasoning fixture should be JSON");
    let item = frame
        .pointer_mut("/params/item")
        .and_then(Value::as_object_mut)
        .expect("reasoning fixture should carry an item");
    if let Some(value) = started_at_ms {
        item.insert("startedAtMs".to_owned(), value);
    }
    if let Some(value) = completed_at_ms {
        item.insert("completedAtMs".to_owned(), value);
    }
    serde_json::to_vec(&frame).expect("reasoning fixture should encode")
}

#[test]
fn protocol_admits_codex_0166_nested_reasoning_timing() {
    let mut actor = active_protocol_actor();
    // The exact 0.166.0 shapes: outer and nested timing, 53-byte item ID.
    let item_id = "rs_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    assert_eq!(item_id.len(), 53);
    let started = serde_json::to_vec(&json!({
        "method": "item/started",
        "params": {
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": 1_793_910_000_000_u64,
            "item": {
                "id": item_id,
                "type": "reasoning",
                "content": [],
                "summary": [],
                "startedAtMs": 1_793_910_000_000_u64,
                "completedAtMs": null,
            },
        },
    }))
    .expect("start fixture should encode");
    let completed = serde_json::to_vec(&json!({
        "method": "item/completed",
        "params": {
            "threadId": "thread-1",
            "turnId": "turn-1",
            "completedAtMs": 1_793_910_002_000_u64,
            "item": {
                "id": item_id,
                "type": "reasoning",
                "content": [],
                "summary": [],
                "startedAtMs": 1_793_910_000_000_u64,
                "completedAtMs": 1_793_910_002_000_u64,
            },
        },
    }))
    .expect("completion fixture should encode");
    assert_eq!(
        actor.accept(&started).expect("0.166.0 start should pass"),
        AiCodexAppServerInbound::ReasoningLifecycle { completed: false }
    );
    assert_eq!(
        actor
            .accept(&completed)
            .expect("0.166.0 completion should pass"),
        AiCodexAppServerInbound::ReasoningLifecycle { completed: true }
    );
    assert!(actor.started_item_timings.is_empty());
}

#[test]
fn protocol_keeps_accepting_pre_0166_reasoning_without_nested_timing() {
    let mut actor = active_protocol_actor();
    actor
        .accept(&reasoning_with_item_timing(
            "item/started",
            "reasoning-1",
            None,
            None,
        ))
        .expect("four-key start should pass");
    actor
        .accept(&reasoning_with_item_timing(
            "item/completed",
            "reasoning-1",
            None,
            None,
        ))
        .expect("four-key completion should pass");
}

#[test]
fn protocol_rejects_malformed_nested_reasoning_timing_on_start() {
    for (started_at, completed_at) in [
        (Some(json!(null)), Some(json!(null))),
        (Some(json!("1")), Some(json!(null))),
        (Some(json!(1.5)), Some(json!(null))),
        (Some(json!(true)), Some(json!(null))),
        (Some(json!({})), Some(json!(null))),
        (Some(json!(0)), Some(json!(null))),
        (Some(json!(-1)), Some(json!(null))),
        (Some(json!(MAXIMUM_ITEM_TIMING_MS + 1)), Some(json!(null))),
        (Some(json!(u64::MAX)), Some(json!(null))),
        // A start cannot already have a completion time.
        (Some(json!(1)), Some(json!(2))),
        (None, Some(json!(null))),
        (None, Some(json!(2))),
    ] {
        let mut actor = active_protocol_actor();
        assert!(
            matches!(
                actor.accept(&reasoning_with_item_timing(
                    "item/started",
                    "reasoning-1",
                    started_at.clone(),
                    completed_at.clone(),
                )),
                Err(ProviderError::Rejected)
            ),
            "start timing should be rejected: {started_at:?} {completed_at:?}"
        );
    }
}

#[test]
fn protocol_rejects_malformed_nested_reasoning_timing_on_completion() {
    for (started_at, completed_at) in [
        // Completion must carry both timestamps as positive integers.
        (Some(json!(100)), None),
        (Some(json!(100)), Some(json!(null))),
        (None, Some(json!(100))),
        (Some(json!(100)), Some(json!(0))),
        (Some(json!(100)), Some(json!(-1))),
        (Some(json!(100)), Some(json!("101"))),
        (Some(json!(100)), Some(json!(101.5))),
        (Some(json!(100)), Some(json!(MAXIMUM_ITEM_TIMING_MS + 1))),
        // A completion cannot precede the start it reports.
        (Some(json!(100)), Some(json!(99))),
        // The start time must match the one observed on item/started.
        (Some(json!(101)), Some(json!(200))),
    ] {
        let mut actor = active_protocol_actor();
        actor
            .accept(&reasoning_with_item_timing(
                "item/started",
                "reasoning-1",
                Some(json!(100)),
                Some(json!(null)),
            ))
            .expect("timed start should pass");
        assert!(
            matches!(
                actor.accept(&reasoning_with_item_timing(
                    "item/completed",
                    "reasoning-1",
                    started_at.clone(),
                    completed_at.clone(),
                )),
                Err(ProviderError::Rejected)
            ),
            "completion timing should be rejected: {started_at:?} {completed_at:?}"
        );
    }

    // An untimed start cannot gain timing at completion.
    let mut actor = active_protocol_actor();
    actor
        .accept(&reasoning_with_item_timing(
            "item/started",
            "reasoning-1",
            None,
            None,
        ))
        .expect("untimed start should pass");
    assert!(matches!(
        actor.accept(&reasoning_with_item_timing(
            "item/completed",
            "reasoning-1",
            Some(json!(1)),
            Some(json!(2)),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_keeps_timed_reasoning_strict_on_everything_else() {
    let timed_params = |item: Value| {
        json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "startedAtMs": 1,
            "item": item,
        })
    };
    let timed_item = || {
        json!({
            "id": "reasoning-1",
            "type": "reasoning",
            "content": [],
            "summary": [],
            "startedAtMs": 1,
            "completedAtMs": null,
        })
    };

    for (key, value) in [
        ("toolCall", json!(true)),
        ("rawContent", json!("hidden reasoning")),
        ("content", json!(["hidden reasoning"])),
        ("summary", json!(["unrequested summary"])),
        ("id", json!("has spaces\n")),
    ] {
        let mut item = timed_item();
        item.as_object_mut()
            .expect("item should be an object")
            .insert(key.to_owned(), value);
        let mut actor = active_protocol_actor();
        assert!(
            matches!(
                actor.accept(&lifecycle_notification("item/started", timed_params(item))),
                Err(ProviderError::Rejected)
            ),
            "{key} should be rejected on a timed item"
        );
    }

    for (thread_id, turn_id) in [("thread-other", "turn-1"), ("thread-1", "turn-other")] {
        let mut actor = active_protocol_actor();
        assert!(matches!(
            actor.accept(&lifecycle_notification(
                "item/started",
                json!({
                    "threadId": thread_id,
                    "turnId": turn_id,
                    "startedAtMs": 1,
                    "item": timed_item(),
                }),
            )),
            Err(ProviderError::Rejected)
        ));
    }

    // A duplicate start, a duplicate completion, and a completion without
    // a start all stay fatal when timing is present.
    let start = reasoning_with_item_timing(
        "item/started",
        "reasoning-1",
        Some(json!(1)),
        Some(json!(null)),
    );
    let complete = reasoning_with_item_timing(
        "item/completed",
        "reasoning-1",
        Some(json!(1)),
        Some(json!(2)),
    );
    let mut actor = active_protocol_actor();
    actor.accept(&start).expect("first start should pass");
    assert!(matches!(actor.accept(&start), Err(ProviderError::Rejected)));
    let mut actor = active_protocol_actor();
    actor.accept(&start).expect("start should pass");
    actor.accept(&complete).expect("completion should pass");
    assert!(matches!(
        actor.accept(&complete),
        Err(ProviderError::Rejected)
    ));
    let mut actor = active_protocol_actor();
    actor.accept(&start).expect("start should pass");
    actor.accept(&complete).expect("completion should pass");
    assert!(matches!(actor.accept(&start), Err(ProviderError::Rejected)));
    let mut actor = active_protocol_actor();
    assert!(matches!(
        actor.accept(&complete),
        Err(ProviderError::Rejected)
    ));

    // The shared lifecycle flood ceiling still applies to timed items.
    let mut actor = active_protocol_actor();
    for index in 0..MAXIMUM_TEXT_BLOCKS {
        actor
            .accept(&reasoning_with_item_timing(
                "item/started",
                &format!("reasoning-{index}"),
                Some(json!(1)),
                Some(json!(null)),
            ))
            .expect("starts below the ceiling should pass");
    }
    assert!(matches!(
        actor.accept(&reasoning_with_item_timing(
            "item/started",
            "reasoning-over",
            Some(json!(1)),
            Some(json!(null)),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn protocol_admits_codex_0166_nested_timing_on_dynamic_tool_items() {
    let definition = dynamic_tool();
    let start = |actor: &mut AiCodexAppServerProtocolActor| {
        let thread_id = start_bound_dynamic_thread(actor, std::slice::from_ref(&definition));
        let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
            ModelRequest {
                instructions: Vec::new(),
                continuation_mode: ModelContinuationMode::ProviderRetained,
                tools: vec![definition.clone()],
                ..model_request()
            },
            &AiCodexAppServerBootstrapInstructions::disabled(),
        )
        .expect("retained dynamic input should validate");
        start_bound_dynamic_turn(actor, &thread_id, &input, "turn-timed", 3);
        thread_id
    };
    let lifecycle = |thread_id: &str, started_at: Value| {
        lifecycle_notification(
            "item/started",
            json!({
                "threadId": thread_id,
                "turnId": "turn-timed",
                "startedAtMs": 5,
                "item": {
                    "arguments": {"Limit": 3},
                    "contentItems": null,
                    "durationMs": null,
                    "id": "call-timed",
                    "namespace": null,
                    "status": "inProgress",
                    "success": null,
                    "tool": "inventory_count",
                    "type": "dynamicToolCall",
                    "startedAtMs": started_at,
                    "completedAtMs": null,
                },
            }),
        )
    };

    let mut actor = initialized_protocol_actor();
    let thread_id = start(&mut actor);
    assert!(matches!(
        actor.accept(&lifecycle(&thread_id, json!(5))),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: false,
            ..
        })
    ));
    assert_eq!(actor.started_item_timings.get("call-timed"), Some(&5));

    for malformed in [json!(0), json!(-1), json!("5"), json!(1.5), Value::Null] {
        let mut actor = initialized_protocol_actor();
        let thread_id = start(&mut actor);
        assert!(matches!(
            actor.accept(&lifecycle(&thread_id, malformed)),
            Err(ProviderError::Rejected)
        ));
    }
}

#[test]
fn validate_item_timing_documents_the_admitted_shapes() {
    let item = |value: Value| value.as_object().expect("item should be an object").clone();
    let empty = item(json!({}));
    assert_eq!(validate_item_timing("item/started", &empty).unwrap(), None);
    assert_eq!(
        validate_item_timing("item/completed", &empty).unwrap(),
        None
    );
    assert_eq!(
        validate_item_timing(
            "item/started",
            &item(json!({"startedAtMs": 5, "completedAtMs": null}))
        )
        .unwrap(),
        Some(5)
    );
    assert_eq!(
        validate_item_timing("item/started", &item(json!({"startedAtMs": 5}))).unwrap(),
        Some(5)
    );
    assert_eq!(
        validate_item_timing(
            "item/completed",
            &item(json!({"startedAtMs": 5, "completedAtMs": 5}))
        )
        .unwrap(),
        Some(5)
    );
    assert_eq!(
        validate_item_timing(
            "item/completed",
            &item(json!({
                "startedAtMs": MAXIMUM_ITEM_TIMING_MS,
                "completedAtMs": MAXIMUM_ITEM_TIMING_MS,
            }))
        )
        .unwrap(),
        Some(MAXIMUM_ITEM_TIMING_MS)
    );
}

#[test]
fn protocol_admits_codex_0166_nested_timing_on_web_search_items() {
    let mut actor = active_web_search_protocol_actor(ModelWebSearchDomainPolicy::PublicWeb, 2);
    let frame = |method: &str, outer: &str, item: Value| {
        lifecycle_notification(
            method,
            json!({"threadId": "thread-1", "turnId": "turn-1", outer: 5, "item": item}),
        )
    };
    let start = json!({
        "id": "ws-1", "type": "webSearch", "query": "", "action": null, "results": null,
        "startedAtMs": 5, "completedAtMs": null,
    });
    actor
        .accept(&frame("item/started", "startedAtMs", start))
        .expect("0.166.0 web-search start should pass");
    let completed = |started_at: i64| {
        json!({
            "id": "ws-1", "type": "webSearch", "query": "rust", "action": null, "results": null,
            "startedAtMs": started_at, "completedAtMs": 7,
        })
    };
    actor
        .accept(&frame("item/completed", "completedAtMs", completed(5)))
        .expect("0.166.0 web-search completion should pass");
    assert!(actor.started_item_timings.is_empty());

    let mut actor = active_web_search_protocol_actor(ModelWebSearchDomainPolicy::PublicWeb, 2);
    actor
        .accept(&frame(
            "item/started",
            "startedAtMs",
            json!({
                "id": "ws-1", "type": "webSearch", "query": "", "action": null,
                "results": null, "startedAtMs": 5, "completedAtMs": null,
            }),
        ))
        .expect("0.166.0 web-search start should pass");
    assert!(matches!(
        actor.accept(&frame("item/completed", "completedAtMs", completed(6))),
        Err(ProviderError::Rejected)
    ));

    let mut actor = active_web_search_protocol_actor(ModelWebSearchDomainPolicy::PublicWeb, 2);
    assert!(matches!(
        actor.accept(&frame(
            "item/started",
            "startedAtMs",
            json!({
                "id": "ws-1", "type": "webSearch", "query": "", "action": null,
                "results": null, "startedAtMs": "5", "completedAtMs": null,
            }),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn native_sleep_admits_codex_0166_nested_timing_and_binds_completion() {
    let timed = |thread: &str, method: &str, started_at: Value, completed_at: Value| {
        let mut frame: Value =
            serde_json::from_slice(&sleep_notification(thread, method, json!(1000))).unwrap();
        frame["params"]["item"]["startedAtMs"] = started_at;
        frame["params"]["item"]["completedAtMs"] = completed_at;
        serde_json::to_vec(&frame).unwrap()
    };
    let (mut actor, thread) = actor_after_native_control_replies();
    actor
        .accept(&timed(&thread, "item/started", json!(5), Value::Null))
        .expect("0.166.0 sleep start should pass");
    actor
        .accept(&timed(&thread, "item/completed", json!(5), json!(6)))
        .expect("0.166.0 sleep completion should pass");
    assert!(actor.started_item_timings.is_empty());

    let (mut actor, thread) = actor_after_native_control_replies();
    actor
        .accept(&timed(&thread, "item/started", json!(5), Value::Null))
        .expect("0.166.0 sleep start should pass");
    assert!(
        actor
            .accept(&timed(&thread, "item/completed", json!(4), json!(6)))
            .is_err()
    );

    let (mut actor, thread) = actor_after_native_control_replies();
    assert!(
        actor
            .accept(&timed(&thread, "item/started", json!("5"), Value::Null))
            .is_err()
    );
}

#[test]
fn nested_reasoning_timing_does_not_leak_across_turns() {
    let mut actor = active_protocol_actor();
    actor
        .accept(&reasoning_with_item_timing(
            "item/started",
            "reasoning-1",
            Some(json!(1)),
            Some(json!(null)),
        ))
        .expect("timed start should pass");
    assert_eq!(actor.started_item_timings.len(), 1);
    actor
        .accept(&lifecycle_notification(
            "turn/completed",
            json!({
                "threadId": "thread-1",
                "turn": {"id": "turn-1", "status": "completed", "items": [], "error": null},
            }),
        ))
        .expect("turn completion should pass");
    assert!(actor.started_item_timings.is_empty());
}
