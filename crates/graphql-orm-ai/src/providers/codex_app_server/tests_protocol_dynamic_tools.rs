//! Dynamic tool request and response protocol tests.

use serde_json::{Value, json};

use super::constants::DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES;
use super::tests::{
    dynamic_model_request, dynamic_tool, initialized_protocol_actor, lifecycle_notification,
    start_bound_dynamic_thread, start_bound_dynamic_turn, thread_started_notification,
    turn_completed_notification, turn_started_notification,
};
use super::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerInbound, AiCodexAppServerProtocolActor,
    AiCodexAppServerTurnInput,
};
use crate::{ModelReasoningEffort, ProviderDynamicToolResult, ProviderError};

#[test]
fn schema_invalid_dynamic_request_can_be_corrected_in_the_same_turn() {
    let tool = dynamic_tool();
    let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
    let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
        "model-1",
        &bootstrap,
        "Call the supplied count tool.",
        vec![tool.clone()],
        tool.tool_id.clone(),
        ModelReasoningEffort::Unspecified,
        128,
    )
    .unwrap();
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-correction", 3);
    for (request_id, arguments, invalid) in [
        (10, json!({"Limit":"wrong-type"}), true),
        (11, json!({"Limit":3}), false),
    ] {
        let call_id = format!("call-{request_id}");
        let item = json!({"arguments":arguments,"id":call_id,"namespace":null,
            "status":"inProgress","tool":tool.provider_name,"type":"dynamicToolCall"});
        actor
            .accept(&lifecycle_notification(
                "item/started",
                json!({
                    "item":item,"startedAtMs":1,"threadId":thread_id,"turnId":"turn-correction"
                }),
            ))
            .expect("a model mistake in a known lifecycle is not a protocol violation");
        let frame =
            serde_json::to_vec(&json!({"id":request_id,"method":"item/tool/call","params":{
                "arguments":arguments,"callId":call_id,"namespace":null,"threadId":thread_id,
                "tool":tool.provider_name,"turnId":"turn-correction"
            }}))
            .unwrap();
        let result = match actor.accept(&frame).unwrap() {
            AiCodexAppServerInbound::InvalidDynamicToolCall { call, .. } if invalid => {
                assert_eq!(call.rejected_arguments(), &arguments);
                assert!(!format!("{call:?}").contains("wrong-type"));
                ProviderDynamicToolResult::persisted(
                    call.call_id().to_owned(),
                    call.tool_id().to_owned(),
                    crate::AiApplicationToolFailureEnvelope::new(
                        crate::AiApplicationToolFailureCode::InvalidArguments,
                    )
                    .to_json(),
                )
                .unwrap()
            }
            AiCodexAppServerInbound::DynamicToolCall { call, .. } if !invalid => {
                ProviderDynamicToolResult::new(&call, json!({"count":3})).unwrap()
            }
            _ => panic!("invalid arguments must never become an executable call"),
        };
        actor.dynamic_tool_response(request_id, &result).unwrap();
        let mut completed = item;
        completed["status"] = json!("completed");
        completed["success"] = json!(true);
        completed["contentItems"] = json!([]);
        actor.accept(&lifecycle_notification("item/completed", json!({
            "item":completed,"completedAtMs":2,"threadId":thread_id,"turnId":"turn-correction"
        }))).unwrap();
        assert!(actor.dynamic_tool_response(request_id, &result).is_err());
        assert!(
            actor.accept(&frame).is_err(),
            "a completed callback cannot be replayed"
        );
    }
}

#[test]
fn retained_dynamic_readiness_response_is_fixed_exact_and_settleable() {
    let bootstrap = AiCodexAppServerBootstrapInstructions::disabled();
    let tool = dynamic_tool();
    let input = AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe(
        "model-1",
        &bootstrap,
        "Call inventory_count once with Limit 3.",
        vec![tool.clone()],
        tool.tool_id.clone(),
        ModelReasoningEffort::Unspecified,
        128,
    )
    .expect("readiness input should validate");
    let mut actor = initialized_protocol_actor();
    let thread_id = start_bound_dynamic_thread(&mut actor, std::slice::from_ref(&tool));
    start_bound_dynamic_turn(&mut actor, &thread_id, &input, "turn-readiness-1", 3);

    let started = lifecycle_notification(
        "item/started",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "id": "call-readiness-1",
                "namespace": null,
                "status": "inProgress",
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "startedAtMs": 1,
            "threadId": thread_id,
            "turnId": "turn-readiness-1"
        }),
    );
    actor
        .accept(&started)
        .expect("readiness lifecycle should start");
    let request = serde_json::to_vec(&json!({
        "id": 0,
        "method": "item/tool/call",
        "params": {
            "arguments": {"Limit": 3},
            "callId": "call-readiness-1",
            "namespace": null,
            "threadId": thread_id,
            "tool": "inventory_count",
            "turnId": "turn-readiness-1"
        }
    }))
    .expect("readiness call should encode");
    assert!(matches!(
        actor.accept(&request),
        Ok(AiCodexAppServerInbound::DynamicToolCall { request_id: 0, .. })
    ));

    let response = String::from_utf8(
        actor
            .dynamic_tool_readiness_response(0)
            .expect("exact readiness call should receive the fixed response"),
    )
    .expect("readiness response should be UTF-8");
    assert!(response.contains("\\\"ready\\\":true"));
    assert!(!response.contains("count"));
    assert!(matches!(
        actor.dynamic_tool_readiness_response(0),
        Err(ProviderError::Rejected)
    ));

    let completed = lifecycle_notification(
        "item/completed",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "contentItems": [{"type": "inputText", "text": "{\"ready\":true}"}],
                "durationMs": 2,
                "id": "call-readiness-1",
                "namespace": null,
                "status": "completed",
                "success": true,
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "completedAtMs": 3,
            "threadId": thread_id,
            "turnId": "turn-readiness-1"
        }),
    );
    actor
        .accept(&completed)
        .expect("fixed readiness result should settle");
    actor
        .accept(&turn_completed_notification(&thread_id, "turn-readiness-1"))
        .expect("readiness turn should complete");
    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id)
        .expect("readiness cursor should validate");
    actor
        .delete_thread(&cursor)
        .expect("settled readiness thread should be deletable");
}

#[test]
fn experimental_protocol_admits_only_an_exact_offered_dynamic_call_and_response() {
    let mut guard =
        AiCodexAppServerProtocolActor::new(64 * 1024).expect("test guard should validate");
    let initialize = String::from_utf8(
        guard
            .initialize_with_dynamic_tools("test_client", "Test Client", "1.0.0")
            .expect("experimental initialize should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(initialize.contains("\"experimentalApi\":true"));
    guard
        .accept(br#"{"id":1,"result":{"userAgent":"test"}}"#)
        .expect("initialize response should bind");
    guard
        .initialized()
        .expect("initialized notification should encode");
    let input = AiCodexAppServerTurnInput::try_from_dynamic_request(dynamic_model_request())
        .expect("dynamic request should convert");
    let start = String::from_utf8(
        guard
            .start_dynamic_thread(&input)
            .expect("dynamic thread should encode"),
    )
    .expect("frame should be UTF-8");
    assert!(start.contains("\"dynamicTools\""));
    assert!(start.contains("\"inventory_count\""));
    assert!(start.contains("\"ephemeral\":true"));
    assert!(start.contains("\"approvalPolicy\":\"never\""));
    assert!(start.contains("\"sandbox\":\"read-only\""));
    let start_value: Value =
        serde_json::from_str(start.trim()).expect("dynamic start should remain valid JSON");
    for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
        assert_eq!(
            start_value.pointer(&format!("/params/config/features.{feature}")),
            Some(&Value::Bool(false)),
            "thread config must disable native feature {feature}"
        );
    }
    assert_eq!(
        start_value.pointer("/params/environments"),
        Some(&json!([]))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.shell_tool"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.unified_exec"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.code_mode"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.code_mode_host"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.code_mode_only"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.apps"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.browser_use"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/features.computer_use"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/tools.update_plan.enabled"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        start_value.pointer("/params/config/web_search"),
        Some(&Value::String("disabled".to_owned()))
    );
    guard
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .expect("thread response should bind");
    guard
        .accept(&thread_started_notification("thread-1"))
        .expect("thread notification should bind");
    let turn = String::from_utf8(
        guard
            .start_turn("thread-1", &input)
            .expect("turn request should encode"),
    )
    .expect("turn frame should be UTF-8");
    let turn_value: Value =
        serde_json::from_str(turn.trim()).expect("turn should remain valid JSON");
    assert_eq!(turn_value.pointer("/params/environments"), Some(&json!([])));
    guard
        .accept(br#"{"id":3,"result":{"turn":{"id":"turn-dynamic-1"}}}"#)
        .expect("turn response should bind");
    guard
        .accept(&turn_started_notification("thread-1", "turn-dynamic-1"))
        .expect("turn notification should bind");

    let started = lifecycle_notification(
        "item/started",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "id": "call-dynamic-1",
                "namespace": null,
                "status": "inProgress",
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "startedAtMs": 1,
            "threadId": "thread-1",
            "turnId": "turn-dynamic-1"
        }),
    );
    assert!(matches!(
        guard.accept(&started),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: false,
            ..
        })
    ));

    let request = serde_json::to_vec(&json!({
        "id": 0,
        "method": "item/tool/call",
        "params": {
            "arguments": {"Limit": 3},
            "callId": "call-dynamic-1",
            "namespace": null,
            "threadId": "thread-1",
            "tool": "inventory_count",
            "turnId": "turn-dynamic-1"
        }
    }))
    .expect("request should encode");
    let call = match guard
        .accept(&request)
        .expect("exact call should be admitted")
    {
        AiCodexAppServerInbound::DynamicToolCall {
            request_id,
            thread_id,
            turn_id,
            call,
        } => {
            assert_eq!(request_id, 0);
            assert_eq!(thread_id, "thread-1");
            assert_eq!(turn_id, "turn-dynamic-1");
            call
        }
        _ => panic!("unexpected protocol value"),
    };
    let result =
        ProviderDynamicToolResult::new(&call, json!({"count": 3})).expect("result should validate");
    let response = String::from_utf8(
        guard
            .dynamic_tool_response(0, &result)
            .expect("exact response should encode"),
    )
    .expect("response should be UTF-8");
    assert!(response.contains("\"success\":true"));
    assert!(response.contains("\\\"count\\\":3"));
    let completed = lifecycle_notification(
        "item/completed",
        json!({
            "item": {
                "arguments": {"Limit": 3},
                "contentItems": [{"type": "inputText", "text": "{\"count\":3}"}],
                "durationMs": 2,
                "id": "call-dynamic-1",
                "namespace": null,
                "status": "completed",
                "success": true,
                "tool": "inventory_count",
                "type": "dynamicToolCall"
            },
            "completedAtMs": 3,
            "threadId": "thread-1",
            "turnId": "turn-dynamic-1"
        }),
    );
    assert!(matches!(
        guard.accept(&completed),
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            completed: true,
            ..
        })
    ));
    assert!(matches!(
        guard.dynamic_tool_response(0, &result),
        Err(ProviderError::Rejected)
    ));

    let unknown = serde_json::to_vec(&json!({
        "id": 42,
        "method": "item/tool/call",
        "params": {
            "arguments": {},
            "callId": "call-2",
            "namespace": null,
            "threadId": "thread-1",
            "tool": "unregistered",
            "turnId": "turn-dynamic-1"
        }
    }))
    .expect("request should encode");
    assert!(matches!(
        guard.accept(&unknown),
        Err(ProviderError::Rejected)
    ));

    let swapped_thread = serde_json::to_vec(&json!({
        "id": 43,
        "method": "item/tool/call",
        "params": {
            "arguments": {"Limit": 3},
            "callId": "call-dynamic-2",
            "namespace": null,
            "threadId": "thread-other",
            "tool": "inventory_count",
            "turnId": "turn-dynamic-1"
        }
    }))
    .expect("request should encode");
    assert!(matches!(
        guard.accept(&swapped_thread),
        Err(ProviderError::Rejected)
    ));
}
