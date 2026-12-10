use serde_json::{Value, json};

use crate::{ModelToolDefinition, ProviderDynamicToolResult, ProviderError};

use super::{AiGrokAcpSdkBroker, AiGrokAcpSdkInbound, MAX_SDK_CALLS};

fn definition() -> ModelToolDefinition {
    ModelToolDefinition {
        tool_id: "capabilities.discover".to_owned(),
        provider_name: "discover".to_owned(),
        fingerprint: "reviewed-definition-v1".to_owned(),
        description: "Discover authorized read capabilities".to_owned(),
        parameters: json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"],"additionalProperties":false}),
        strict: true,
        defer_loading: false,
    }
}

fn broker(maximum_calls: usize) -> AiGrokAcpSdkBroker {
    AiGrokAcpSdkBroker::new(
        "sdk-1".into(),
        "prompt-1".into(),
        vec![definition()],
        maximum_calls,
        4096,
        32768,
    )
    .unwrap()
}

fn request(id: u64, method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":"_x.ai/mcp/sdk_call","params":{
        "serverId":"sdk-1","message":{"jsonrpc":"2.0","id":id+100,"method":method,"params":params}
    }}))
    .unwrap()
}

fn initialize(broker: &mut AiGrokAcpSdkBroker) {
    assert!(matches!(
        broker.accept(&request(
            1,
            "initialize",
            json!({"protocolVersion":"2025-03-26"})
        )),
        Ok(AiGrokAcpSdkInbound::Response(_))
    ));
}

#[test]
fn exact_definition_capacity_admits_large_bootstrap_and_rejects_overflow() {
    let make = |count: usize| {
        let tools = (0..count)
            .map(|index| {
                let mut tool = definition();
                tool.tool_id = format!("test.tool.{index}");
                tool.provider_name = format!("tool_{index}");
                tool.fingerprint = format!("{index:064x}");
                tool
            })
            .collect();
        AiGrokAcpSdkBroker::new(
            "sdk-1".into(),
            "prompt-1".into(),
            tools,
            1,
            1024 * 1024,
            4 * 1024 * 1024,
        )
    };
    for count in [65, 90, 128] {
        let mut broker = make(count).expect("bounded exact definitions should be admitted");
        initialize(&mut broker);
        assert!(matches!(
            broker.accept(&request(2, "tools/list", json!({}))),
            Ok(AiGrokAcpSdkInbound::Response(_))
        ));
        assert_eq!(broker.tools.len(), count);
    }
    assert!(matches!(make(129), Err(ProviderError::InvalidRequest)));
}

#[test]
fn callback_capacity_is_independent_of_definition_count_and_remains_bounded() {
    let mut broker = AiGrokAcpSdkBroker::new(
        "sdk-1".into(),
        "prompt-1".into(),
        vec![definition()],
        MAX_SDK_CALLS,
        4096,
        64 * 1024 * 1024,
    )
    .unwrap();
    initialize(&mut broker);
    broker.accept(&request(2, "tools/list", json!({}))).unwrap();
    for ordinal in 1..=MAX_SDK_CALLS {
        let frame = request(
            ordinal as u64 + 2,
            "tools/call",
            json!({"name":"discover","arguments":{"query":"fixture"}}),
        );
        let AiGrokAcpSdkInbound::ToolCall(call) = broker.accept(&frame).unwrap() else {
            panic!("callback {ordinal} must be admitted, including 65 and 1024");
        };
        let result = ProviderDynamicToolResult::new(&call, json!({"items":[]})).unwrap();
        broker.tool_response(&result).unwrap();
    }
    assert!(
        broker
            .accept(&request(
                MAX_SDK_CALLS as u64 + 3,
                "tools/call",
                json!({"name":"discover","arguments":{"query":"fixture"}})
            ))
            .is_err()
    );
    assert!(
        AiGrokAcpSdkBroker::new(
            "sdk-1".into(),
            "prompt-1".into(),
            vec![definition()],
            MAX_SDK_CALLS + 1,
            4096,
            64 * 1024 * 1024
        )
        .is_err()
    );
}

#[test]
fn observed_1040_sdk_handshake_falls_back_from_discovery_to_legacy_mcp() {
    let mut broker = broker(1);
    let AiGrokAcpSdkInbound::Response(response) = broker
        .accept(&request(0, "server/discover", json!({})))
        .unwrap()
    else {
        panic!("discovery")
    };
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["result"]["error"]["code"], -32601);
    // The legacy MCP fallback restarts its inner ID counter after the
    // server/discover probe, while ACP outer correlation remains unique.
    let mut legacy: Value = serde_json::from_slice(&request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25"}),
    ))
    .unwrap();
    legacy["params"]["message"]["id"] = json!(100);
    assert!(matches!(
        broker.accept(&serde_json::to_vec(&legacy).unwrap()),
        Ok(AiGrokAcpSdkInbound::Response(_))
    ));
    assert!(matches!(
        broker.accept(&request(2, "tools/list", json!({}))),
        Ok(AiGrokAcpSdkInbound::Response(_))
    ));
    assert!(
        broker
            .accept(&request(3, "server/discover", json!({})))
            .is_err()
    );
}

#[test]
fn exact_broker_bridge_uses_coordinator_result_and_rejects_replay() {
    let mut broker = broker(2);
    initialize(&mut broker);
    let AiGrokAcpSdkInbound::Response(list) =
        broker.accept(&request(2, "tools/list", json!({}))).unwrap()
    else {
        panic!("list")
    };
    let list: Value = serde_json::from_slice(&list).unwrap();
    assert_eq!(list["result"]["result"]["tools"][0]["name"], "discover");
    let frame = request(
        3,
        "tools/call",
        json!({"name":"discover","arguments":{"query":"fixture"}}),
    );
    let AiGrokAcpSdkInbound::ToolCall(call) = broker.accept(&frame).unwrap() else {
        panic!("call")
    };
    assert_eq!(call.tool_id(), "capabilities.discover");
    assert_eq!(call.tool_fingerprint(), "reviewed-definition-v1");
    assert_eq!(call.response_id(), "prompt-1");
    assert!(broker.has_pending_calls());
    let result = ProviderDynamicToolResult::new(&call, json!({"items":[]})).unwrap();
    let response: Value = serde_json::from_slice(&broker.tool_response(&result).unwrap()).unwrap();
    assert_eq!(response["id"], 3);
    assert_eq!(response["result"]["id"], 103);
    assert_eq!(
        response["result"]["result"]["content"][0]["text"],
        "{\"items\":[]}"
    );
    assert!(!broker.has_pending_calls());
    assert!(broker.accept(&frame).is_err());
    assert!(broker.accept(&request(4, "tools/list", json!({}))).is_err());
}

#[test]
fn unknown_server_tools_and_preinitialize_requests_fail_closed() {
    let mut wrong_server: Value =
        serde_json::from_slice(&request(2, "tools/list", json!({}))).unwrap();
    wrong_server["params"]["serverId"] = json!("ambient-server");
    for frame in [
        serde_json::to_vec(&wrong_server).unwrap(),
        request(2, "sampling/createMessage", json!({})),
        request(
            2,
            "tools/call",
            json!({"name":"bash","arguments":{"query":"fixture"}}),
        ),
    ] {
        let mut broker = broker(2);
        initialize(&mut broker);
        assert!(broker.accept(&frame).is_err());
        assert!(broker.accept(&request(3, "tools/list", json!({}))).is_err());
    }
    assert!(
        broker(2)
            .accept(&request(
                1,
                "tools/call",
                json!({"name":"discover","arguments":{"query":"fixture"}})
            ))
            .is_err()
    );
}

#[test]
fn schema_invalid_sdk_call_can_be_corrected_without_restarting_the_broker() {
    let mut broker = broker(2);
    initialize(&mut broker);
    let frame = request(
        2,
        "tools/call",
        json!({"name":"discover","arguments":{"query":42}}),
    );
    let AiGrokAcpSdkInbound::InvalidToolCall(call) = broker.accept(&frame).unwrap() else {
        panic!("invalid arguments must never become an executable call")
    };
    let result = ProviderDynamicToolResult::persisted(
        call.call_id().to_owned(),
        call.tool_id().to_owned(),
        crate::AiApplicationToolFailureEnvelope::new(
            crate::AiApplicationToolFailureCode::InvalidArguments,
        )
        .to_json(),
    )
    .unwrap();
    let response: Value = serde_json::from_slice(&broker.tool_response(&result).unwrap()).unwrap();
    assert_eq!(response["result"]["id"], 102);
    assert!(!broker.has_pending_calls());
    assert!(matches!(
        broker.accept(&request(
            3,
            "tools/call",
            json!({"name":"discover","arguments":{"query":"fixed"}})
        )),
        Ok(AiGrokAcpSdkInbound::ToolCall(_))
    ));
    assert!(
        broker.accept(&frame).is_err(),
        "a rejected request cannot be replayed"
    );
}

#[test]
fn call_and_wire_budgets_fail_closed() {
    let mut broker = broker(1);
    initialize(&mut broker);
    let args = json!({"name":"discover","arguments":{"query":"fixture"}});
    assert!(matches!(
        broker.accept(&request(2, "tools/call", args.clone())),
        Ok(AiGrokAcpSdkInbound::ToolCall(_))
    ));
    assert!(broker.accept(&request(3, "tools/call", args)).is_err());
    let mut bounded =
        AiGrokAcpSdkBroker::new("s".into(), "p".into(), vec![definition()], 1, 256, 256).unwrap();
    assert!(bounded.accept(&vec![b' '; 257]).is_err());
}

#[test]
fn response_swap_replay_and_result_overrun_fail_closed() {
    for mode in [0, 1, 2] {
        let mut broker = broker(1);
        initialize(&mut broker);
        let AiGrokAcpSdkInbound::ToolCall(call) = broker
            .accept(&request(
                2,
                "tools/call",
                json!({"name":"discover","arguments":{"query":"fixture"}}),
            ))
            .unwrap()
        else {
            panic!("call")
        };
        let output = if mode == 2 {
            json!("x".repeat(4096))
        } else {
            json!({})
        };
        let result = ProviderDynamicToolResult::new(&call, output).unwrap();
        if mode == 0 {
            broker.pending.get_mut(call.call_id()).unwrap().tool_id = "wrong".into();
        } else if mode == 1 {
            assert!(broker.tool_response(&result).is_ok());
        }
        assert!(broker.tool_response(&result).is_err());
        assert!(broker.accept(&request(3, "tools/list", json!({}))).is_err());
    }
}

#[test]
fn coordinator_results_cannot_cross_prompt_boundaries() {
    let mut first = broker(1);
    let mut second = AiGrokAcpSdkBroker::new(
        "sdk-1".into(),
        "other-prompt".into(),
        vec![definition()],
        1,
        4096,
        32768,
    )
    .unwrap();
    initialize(&mut first);
    initialize(&mut second);
    let frame = request(
        2,
        "tools/call",
        json!({"name":"discover","arguments":{"query":"fixture"}}),
    );
    let AiGrokAcpSdkInbound::ToolCall(first_call) = first.accept(&frame).unwrap() else {
        panic!("call")
    };
    let AiGrokAcpSdkInbound::ToolCall(second_call) = second.accept(&frame).unwrap() else {
        panic!("call")
    };
    assert_ne!(first_call.call_id(), second_call.call_id());
    let first_result = ProviderDynamicToolResult::new(&first_call, json!({})).unwrap();
    assert!(second.tool_response(&first_result).is_err());
    assert!(first.tool_response(&first_result).is_ok());
}

#[test]
fn compact_schema_batches_and_authorized_multimegabyte_results_fit_bounded_frames() {
    let mut first = definition();
    first.parameters["description"] = json!("s".repeat(600 * 1024));
    let mut second = first.clone();
    second.tool_id = "capabilities.describe".into();
    second.provider_name = "describe".into();
    let mut broker = AiGrokAcpSdkBroker::new(
        "sdk-1".into(),
        "prompt-1".into(),
        vec![first, second],
        4,
        16 * 1024 * 1024,
        64 * 1024 * 1024,
    )
    .unwrap();
    initialize(&mut broker);
    let AiGrokAcpSdkInbound::Response(list) =
        broker.accept(&request(2, "tools/list", json!({}))).unwrap()
    else {
        panic!("list");
    };
    assert!(list.len() > 1024 * 1024 && list.len() < 16 * 1024 * 1024);
    let AiGrokAcpSdkInbound::ToolCall(call) = broker
        .accept(&request(
            3,
            "tools/call",
            json!({"name":"discover","arguments":{"query":"fixture"}}),
        ))
        .unwrap()
    else {
        panic!("call");
    };
    let result =
        ProviderDynamicToolResult::new(&call, json!({"value":"x".repeat(4 * 1024 * 1024)}))
            .unwrap();
    let frame = broker.tool_response(&result).unwrap();
    assert!(frame.len() > 4 * 1024 * 1024 && frame.len() < 16 * 1024 * 1024);
    let AiGrokAcpSdkInbound::ToolCall(call) = broker
        .accept(&request(
            4,
            "tools/call",
            json!({"name":"discover","arguments":{"query":"fixture"}}),
        ))
        .unwrap()
    else {
        panic!("call");
    };
    let result =
        ProviderDynamicToolResult::new(&call, json!({"value":"x".repeat(16 * 1024 * 1024 - 20)}))
            .unwrap();
    assert!(broker.tool_response(&result).is_err());
    assert!(
        AiGrokAcpSdkBroker::new(
            "sdk-1".into(),
            "prompt-1".into(),
            vec![definition()],
            1,
            16 * 1024 * 1024 + 1,
            64 * 1024 * 1024
        )
        .is_err()
    );
}
