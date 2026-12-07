use serde_json::{Value, json};

use super::constants::*;
use super::protocol_actor::*;
use super::protocol_wire::*;
use super::registration::*;
use super::tests_registration_and_projection::{
    actor_after_native_control_replies, sleep_notification,
};
use super::tests_support::*;
use super::turn_input::*;
use super::web_search::*;
use crate::{
    ModelBuiltinTool, ModelContinuationMode, ModelRequest, ModelWebSearchDomainPolicy,
    ProviderError,
};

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
                    "extra": true,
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
        ("extra", json!(true)),
        ("durationMs", json!(1)),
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

#[test]
fn native_web_search_thread_config_is_request_driven_and_allow_domain_aware() {
    let domains = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    let input = web_search_turn(domains, 2);
    let mut actor = initialized_protocol_actor();
    let frame = actor
        .start_fresh_thread(&input)
        .expect("enabled web-search thread should encode");
    let frame: Value = serde_json::from_slice(&frame).expect("thread frame should decode");
    assert_eq!(
        frame.pointer("/params/config/features.standalone_web_search"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        frame.pointer("/params/config/web_search"),
        Some(&json!("live"))
    );
    assert_eq!(
        frame.pointer("/params/config/tools.web_search.allowed_domains"),
        Some(&json!(["example.com"]))
    );
    assert_eq!(actor.thread_web_search_maximum_calls, Some(2));
    assert!(
        frame
            .pointer("/params/developerInstructions")
            .and_then(Value::as_str)
            .is_some_and(|instructions| instructions.contains("at most 2 calls"))
    );
    assert_eq!(
        frame.pointer("/params/config/features.shell_tool"),
        Some(&Value::Bool(false))
    );
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    actor
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    let changed_ceiling = web_search_turn(
        ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
            .expect("allow-domain policy should validate"),
        3,
    );
    assert!(matches!(
        actor.start_turn("thread-1", &changed_ceiling),
        Err(ProviderError::InvalidRequest)
    ));
    actor
        .start_turn("thread-1", &input)
        .expect("the frozen ceiling should remain usable");

    let disabled = initialized_protocol_actor()
        .start_fresh_thread(&turn())
        .expect("disabled web-search thread should encode");
    let disabled: Value = serde_json::from_slice(&disabled).expect("disabled frame should decode");
    assert_eq!(
        disabled.pointer("/params/config/features.standalone_web_search"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        disabled.pointer("/params/config/web_search"),
        Some(&json!("disabled"))
    );

    assert!(matches!(
        AiCodexAppServerTurnInput::try_from_model_request(web_search_model_request(
            ModelWebSearchDomainPolicy::blocked_domains(vec!["example.com".to_owned()])
                .expect("block-domain policy should validate"),
            2,
        )),
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn fresh_actor_adopts_retained_web_search_state_but_bound_actor_rejects_changes() {
    let bootstrap = bootstrap_instructions();
    let domains = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    let request = ModelRequest {
        instructions: Vec::new(),
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: vec![dynamic_tool()],
        builtin_tools: vec![ModelBuiltinTool::WebSearch {
            domains: domains.clone(),
        }],
        maximum_builtin_tool_calls: Some(2),
        ..model_request()
    };
    let input =
        AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request.clone(), &bootstrap)
            .expect("retained web-search input should validate");
    let cursor = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        "thread-retained-web-search",
    )
    .expect("retained cursor should validate");

    let mut fresh_actor = initialized_protocol_actor();
    let resume: Value = serde_json::from_slice(
        &fresh_actor
            .resume_thread(&cursor, &input)
            .expect("a fresh process actor should adopt the retained web-search state"),
    )
    .expect("resume frame should decode");
    assert_eq!(
        resume.pointer("/params/config/tools.web_search.allowed_domains"),
        Some(&json!(["example.com"]))
    );
    fresh_actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-web-search"}}}"#)
        .expect("resume response should bind");
    fresh_actor
        .accept(&thread_started_notification("thread-retained-web-search"))
        .expect("resume notification should bind");
    assert!(fresh_actor.retained_resume_ready(&cursor));
    fresh_actor
        .start_turn("thread-retained-web-search", &input)
        .expect("the adopted web-search state should admit the retained turn");

    let mut changed = request;
    changed.maximum_builtin_tool_calls = Some(3);
    let changed_input =
        AiCodexAppServerTurnInput::try_from_retained_dynamic_request(changed, &bootstrap)
            .expect("changed web-search input remains structurally valid");
    let mut bound_actor = initialized_protocol_actor();
    bound_actor
        .start_persistent_empty_thread_with_web_search(
            input.model(),
            input.reasoning_effort(),
            &bootstrap,
            input.tools(),
            input.web_search(),
        )
        .expect("retained web-search thread should encode");
    bound_actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-retained-web-search"}}}"#)
        .expect("thread response should bind");
    bound_actor
        .accept(&thread_started_notification("thread-retained-web-search"))
        .expect("thread notification should bind");
    assert!(matches!(
        bound_actor.resume_thread(&cursor, &changed_input),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn native_web_search_lifecycle_surfaces_results_and_enforces_turn_ceiling() {
    let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    let mut actor = active_web_search_protocol_actor(policy, 1);
    let started = actor
        .accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {
                    "action": null,
                    "id": "search-1",
                    "query": "",
                    "results": null,
                    "type": "webSearch"
                }
            }),
        ))
        .expect("web-search start should be admitted");
    assert!(matches!(
        started,
        AiCodexAppServerInbound::WebSearchLifecycle {
            ref call_id,
            completed: false,
            ..
        } if call_id == "search-1"
    ));
    let completed = actor
        .accept(&lifecycle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 2,
                "item": {
                    "action": {"queries": null, "query": "example.com", "type": "search"},
                    "id": "search-1",
                    "query": "example.com",
                    "results": [{
                        "domain": "www.example.com",
                        "ref_id": "turn0search0",
                        "snippet": "Example result",
                        "title": "Example Domain",
                        "type": "text_result",
                        "url": "https://www.example.com/"
                    }],
                    "type": "webSearch"
                }
            }),
        ))
        .expect("web-search completion should be admitted");
    match completed {
        AiCodexAppServerInbound::WebSearchLifecycle {
            call_id,
            query,
            results,
            completed,
            ..
        } => {
            assert_eq!(call_id, "search-1");
            assert_eq!(query.as_deref(), Some("example.com"));
            assert!(completed);
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].domain(), "www.example.com");
            assert_eq!(results[0].url(), "https://www.example.com/");
            assert_eq!(results[0].title(), "Example Domain");
            assert_eq!(results[0].snippet(), "Example result");
            assert_eq!(results[0].reference_id(), "turn0search0");
        }
        other => panic!("unexpected inbound: {other:?}"),
    }
    assert!(matches!(
        actor.accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 3,
                "item": {
                    "action": null,
                    "id": "search-2",
                    "query": "",
                    "results": null,
                    "type": "webSearch"
                }
            }),
        )),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn native_web_search_admits_empty_other_and_opaque_result_extensions() {
    let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    let mut actor = active_web_search_protocol_actor(policy, 1);
    actor
        .accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {"action": null, "id": "search-1", "query": "", "results": null, "type": "webSearch"}
            }),
        ))
        .expect("web-search start should be admitted");
    let completed = actor
        .accept(&lifecycle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 2,
                "item": {
                    "action": {"type": "other"},
                    "id": "search-1",
                    "query": "",
                    "results": [
                        {
                            "domain": "www.example.com",
                            "ref_id": "turn0search0",
                            "snippet": "Example result",
                            "thumbnail_url": "https://www.example.com/thumbnail.png",
                            "title": "Example Domain",
                            "type": "text_result",
                            "url": "https://www.example.com/"
                        },
                        {
                            "payload": {"future": true},
                            "type": "future_result"
                        },
                        true
                    ],
                    "type": "webSearch"
                }
            }),
        ))
        .expect("schema-compatible opaque result extensions should be admitted");
    match completed {
        AiCodexAppServerInbound::WebSearchLifecycle {
            action,
            query,
            results,
            completed,
            ..
        } => {
            assert_eq!(action, Some(AiCodexAppServerWebSearchAction::Other));
            assert_eq!(query.as_deref(), Some(""));
            assert!(completed);
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].domain(), "www.example.com");
        }
        other => panic!("unexpected inbound: {other:?}"),
    }
}

#[test]
fn native_web_search_admits_completed_attempt_without_retrievable_page_metadata() {
    let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    let mut actor = active_web_search_protocol_actor(policy, 1);
    actor
        .accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {"action": null, "id": "search-1", "query": "", "results": null, "type": "webSearch"}
            }),
        ))
        .expect("web-search start should be admitted");
    let completed = actor
        .accept(&lifecycle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 2,
                "item": {
                    "action": {"type": "openPage", "url": "http://example.com/missing"},
                    "id": "search-1",
                    "query": "https://example.com/missing",
                    "results": [{
                        "ref_id": "turn0view0",
                        "snippet": "The requested page could not be retrieved.",
                        "title": "Unavailable page",
                        "type": "text_result"
                    }],
                    "type": "webSearch"
                }
            }),
        ))
        .expect("a completed attempt with opaque partial metadata should be admitted");
    match completed {
        AiCodexAppServerInbound::WebSearchLifecycle {
            action,
            results,
            completed,
            ..
        } => {
            assert_eq!(
                action,
                Some(AiCodexAppServerWebSearchAction::OpenPage {
                    url: Some("http://example.com/missing".to_owned())
                })
            );
            assert!(results.is_empty());
            assert!(completed);
        }
        other => panic!("unexpected inbound: {other:?}"),
    }
}

#[test]
fn native_web_search_partial_results_still_enforce_present_domain_and_url_policy() {
    let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    for result in [
        json!({
            "domain": "outside.test",
            "snippet": "No retrievable page.",
            "type": "text_result"
        }),
        json!({
            "snippet": "No retrievable page.",
            "type": "text_result",
            "url": "https://outside.test/missing"
        }),
    ] {
        assert!(matches!(
            parse_web_search_results(Some(&json!([result])), &policy),
            Err(ProviderError::Rejected)
        ));
    }
    assert!(matches!(
        parse_web_search_action(
            Some(&json!({"type": "openPage", "url": "ftp://example.com/file"})),
            "",
            &policy,
        ),
        Err(ProviderError::Rejected)
    ));
    assert_eq!(
        parse_web_search_results(
            Some(&json!([{
                "domain": "example.com",
                "ref_id": "turn0view0",
                "snippet": "Observed over HTTP.",
                "title": "Observed page",
                "type": "text_result",
                "url": "http://example.com/page"
            }])),
            &policy,
        )
        .expect("bounded in-policy HTTP metadata should remain opaque"),
        Vec::new()
    );
}

#[test]
fn native_web_search_bounds_opaque_results_and_requires_search_terms() {
    let oversized = "x".repeat(MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL);
    assert!(matches!(
        parse_web_search_results(
            Some(&json!([{"payload": oversized, "type": "future_result"}])),
            &ModelWebSearchDomainPolicy::PublicWeb,
        ),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        parse_web_search_action(
            Some(&json!({"query": "", "queries": [], "type": "search"})),
            "",
            &ModelWebSearchDomainPolicy::PublicWeb,
        ),
        Err(ProviderError::Rejected)
    ));
    assert!(matches!(
        parse_web_search_action(
            Some(&json!({"queries": ["example.com"], "type": "search"})),
            "",
            &ModelWebSearchDomainPolicy::PublicWeb,
        ),
        Ok(Some(AiCodexAppServerWebSearchAction::Search { .. }))
    ));
}

#[test]
fn native_web_search_rejects_results_outside_the_active_allow_domains() {
    let policy = ModelWebSearchDomainPolicy::allowed_domains(vec!["example.com".to_owned()])
        .expect("allow-domain policy should validate");
    let mut actor = active_web_search_protocol_actor(policy, 1);
    actor
        .accept(&lifecycle_notification(
            "item/started",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "startedAtMs": 1,
                "item": {"action": null, "id": "search-1", "query": "", "results": null, "type": "webSearch"}
            }),
        ))
        .expect("web-search start should be admitted");
    assert!(matches!(
        actor.accept(&lifecycle_notification(
            "item/completed",
            json!({
                "threadId": "thread-1",
                "turnId": "turn-1",
                "completedAtMs": 2,
                "item": {
                    "action": {"query": "outside", "type": "search"},
                    "id": "search-1",
                    "query": "outside",
                    "results": [{
                        "domain": "outside.test",
                        "ref_id": "turn0search0",
                        "snippet": "Outside result",
                        "title": "Outside",
                        "type": "text_result",
                        "url": "https://outside.test/"
                    }],
                    "type": "webSearch"
                }
            }),
        )),
        Err(ProviderError::Rejected)
    ));
}
