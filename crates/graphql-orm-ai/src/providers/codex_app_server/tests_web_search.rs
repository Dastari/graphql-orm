//! Native web-search protocol tests.

use serde_json::{Value, json};

use super::constants::MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL;
use super::tests::{
    active_web_search_protocol_actor, bootstrap_instructions, dynamic_tool,
    initialized_protocol_actor, lifecycle_notification, model_request, thread_started_notification,
    turn, web_search_model_request, web_search_turn,
};
use super::web_search::{
    AiCodexAppServerWebSearchAction, parse_web_search_action, parse_web_search_results,
};
use super::{AiCodexAppServerInbound, AiCodexAppServerTurnInput};
use crate::{
    ModelBuiltinTool, ModelContinuationMode, ModelRequest, ModelWebSearchDomainPolicy,
    ProviderError,
};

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
