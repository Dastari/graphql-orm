use serde_json::{Value, json};

use crate::providers::claude_code::{AiClaudeCodeSdkBroker, AiClaudeCodeSdkInbound};
use crate::{ModelToolDefinition, ProviderDynamicToolResult};

fn sample_tool() -> ModelToolDefinition {
    ModelToolDefinition {
        tool_id: "read.record.v1".to_owned(),
        provider_name: "read_record".to_owned(),
        description: "Read one authorized record".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "recordId": { "type": "string" }
            },
            "required": ["recordId"],
            "additionalProperties": false
        }),
        fingerprint: "1".repeat(64),
        strict: true,
        defer_loading: false,
    }
}

fn control_mcp(outer_id: &str, server: &str, message: Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&json!({
        "type": "control_request",
        "request_id": outer_id,
        "request": {
            "subtype": "mcp_message",
            "server_name": server,
            "message": message,
        }
    }))
    .unwrap();
    bytes.push(b'\n');
    bytes
}

fn initialize_broker(broker: &mut AiClaudeCodeSdkBroker) {
    let init = control_mcp(
        "outer-init",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"}
        }),
    );
    let AiClaudeCodeSdkInbound::Response(bytes) = broker.accept(&init).unwrap() else {
        panic!("expected initialize response");
    };
    let parsed: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["type"], "control_response");
    assert_eq!(parsed["response"]["subtype"], "success");
    assert_eq!(parsed["response"]["request_id"], "outer-init");
    assert_eq!(
        parsed["response"]["response"]["mcp_response"]["result"]["protocolVersion"],
        "2025-06-18"
    );

    let notified = control_mcp(
        "outer-notif",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
    );
    let AiClaudeCodeSdkInbound::Response(_) = broker.accept(&notified).unwrap() else {
        panic!("expected initialized ack");
    };

    let list = control_mcp(
        "outer-list",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }),
    );
    let AiClaudeCodeSdkInbound::Response(bytes) = broker.accept(&list).unwrap() else {
        panic!("expected tools/list response");
    };
    let parsed: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        parsed["response"]["response"]["mcp_response"]["result"]["tools"][0]["name"],
        "read_record"
    );
}

#[test]
fn sdk_broker_round_trip_valid_and_invalid_tool_calls() {
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        16 * 1024,
        64 * 1024,
    )
    .unwrap();
    initialize_broker(&mut broker);

    let valid_call = control_mcp(
        "outer-call-1",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "read_record",
                "arguments": { "recordId": "42" }
            }
        }),
    );
    let AiClaudeCodeSdkInbound::ToolCall(call) = broker.accept(&valid_call).unwrap() else {
        panic!("expected valid ToolCall");
    };
    assert_eq!(call.tool_id(), "read.record.v1");
    assert!(broker.has_pending_calls());

    let result = ProviderDynamicToolResult::new(&call, json!({"ok": true})).unwrap();
    let encoded = broker.tool_response(&result).unwrap();
    let parsed: Value = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(parsed["response"]["request_id"], "outer-call-1");
    assert_eq!(parsed["response"]["response"]["mcp_response"]["id"], 3);
    assert!(!broker.has_pending_calls());

    // Schema-invalid arguments map to InvalidToolCall (durable rejection only).
    let invalid_call = control_mcp(
        "outer-call-2",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "read_record",
                "arguments": { "wrong": 123 }
            }
        }),
    );
    let AiClaudeCodeSdkInbound::InvalidToolCall(invalid) = broker.accept(&invalid_call).unwrap()
    else {
        panic!("expected InvalidToolCall");
    };
    assert_eq!(invalid.tool_id(), "read.record.v1");
    assert!(broker.has_pending_calls());
}

#[test]
fn sdk_broker_refuses_outer_and_inner_id_replay_and_poisons() {
    // Outer ID replay
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        16 * 1024,
        64 * 1024,
    )
    .unwrap();
    initialize_broker(&mut broker);
    let replay_outer = control_mcp(
        "outer-list",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {"name": "read_record", "arguments": {"recordId": "1"}}
        }),
    );
    assert!(broker.accept(&replay_outer).is_err());
    // Poisoned codec refuses subsequent valid frames.
    let next_valid = control_mcp(
        "outer-after-poison",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "tools/call",
            "params": {"name": "read_record", "arguments": {"recordId": "1"}}
        }),
    );
    assert!(broker.accept(&next_valid).is_err());

    // Inner ID replay
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        16 * 1024,
        64 * 1024,
    )
    .unwrap();
    initialize_broker(&mut broker);
    let replay_inner = control_mcp(
        "outer-fresh",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 2, // already used by tools/list
            "method": "tools/call",
            "params": {"name": "read_record", "arguments": {"recordId": "1"}}
        }),
    );
    assert!(broker.accept(&replay_inner).is_err());
}

#[test]
fn sdk_broker_refuses_unoffered_tool_unknown_method_and_ceilings() {
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        1,
        1024,
        2048,
    )
    .unwrap();
    initialize_broker(&mut broker);

    // Unoffered tool fails closed.
    let unoffered = control_mcp(
        "outer-unoffered",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "bash", "arguments": {"command": "id"}}
        }),
    );
    assert!(broker.accept(&unoffered).is_err());

    // Unknown MCP method fails closed.
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        1,
        4096,
        16384,
    )
    .unwrap();
    initialize_broker(&mut broker);
    let resources = control_mcp(
        "outer-res",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "resources/list",
            "params": {}
        }),
    );
    assert!(broker.accept(&resources).is_err());

    // Call ceiling holds (max 1 call).
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        1,
        4096,
        16384,
    )
    .unwrap();
    initialize_broker(&mut broker);
    let call_one = control_mcp(
        "outer-c1",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {"name": "read_record", "arguments": {"recordId": "1"}}
        }),
    );
    let AiClaudeCodeSdkInbound::ToolCall(call) = broker.accept(&call_one).unwrap() else {
        panic!("first call should succeed");
    };
    let result = ProviderDynamicToolResult::new(&call, json!({"ok": true})).unwrap();
    broker.tool_response(&result).unwrap();

    let call_two = control_mcp(
        "outer-c2",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {"name": "read_record", "arguments": {"recordId": "2"}}
        }),
    );
    assert!(broker.accept(&call_two).is_err());

    // Byte ceiling holds.
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        512,
        1024,
    )
    .unwrap();
    let oversized = vec![b' '; 600];
    assert!(broker.accept(&oversized).is_err());
}

#[test]
fn sdk_broker_accepts_optional_flush_bool_and_rejects_arbitrary_outer_keys() {
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        16 * 1024,
        64 * 1024,
    )
    .unwrap();

    // Real 2.1.351 sends `"flush": true` as an optional fourth outer key.
    let mut with_flush = serde_json::to_vec(&json!({
        "type": "control_request",
        "request_id": "outer-flush-init",
        "flush": true,
        "request": {
            "subtype": "mcp_message",
            "server_name": "broker",
            "message": {
                "jsonrpc": "2.0",
                "id": 0,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25"}
            }
        }
    }))
    .unwrap();
    with_flush.push(b'\n');
    let AiClaudeCodeSdkInbound::Response(_) = broker
        .accept(&with_flush)
        .expect("optional flush: true boolean must be accepted")
    else {
        panic!("expected initialize response");
    };

    // Non-boolean `flush` must still be rejected.
    let mut non_bool_flush = serde_json::to_vec(&json!({
        "type": "control_request",
        "request_id": "outer-bad-flush",
        "flush": "yes",
        "request": {
            "subtype": "mcp_message",
            "server_name": "broker",
            "message": {
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }
        }
    }))
    .unwrap();
    non_bool_flush.push(b'\n');
    assert!(broker.accept(&non_bool_flush).is_err());

    // Arbitrary fourth outer key must be rejected.
    let mut broker2 = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        16 * 1024,
        64 * 1024,
    )
    .unwrap();
    let mut extra_key = serde_json::to_vec(&json!({
        "type": "control_request",
        "request_id": "outer-extra",
        "unexpected_extra": true,
        "request": {
            "subtype": "mcp_message",
            "server_name": "broker",
            "message": {
                "jsonrpc": "2.0",
                "id": 0,
                "method": "initialize",
                "params": {"protocolVersion": "2025-11-25"}
            }
        }
    }))
    .unwrap();
    extra_key.push(b'\n');
    assert!(broker2.accept(&extra_key).is_err());
}

#[test]
fn sdk_broker_refuses_tools_call_before_tools_list_completes() {
    let mut broker = AiClaudeCodeSdkBroker::new(
        "broker".into(),
        "claude-turn-1".into(),
        vec![sample_tool()],
        8,
        16 * 1024,
        64 * 1024,
    )
    .unwrap();

    // Only MCP initialize (missing notifications/initialized and tools/list).
    let init = control_mcp(
        "outer-init",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-11-25"}
        }),
    );
    assert!(broker.accept(&init).is_ok());

    let premature_call = control_mcp(
        "outer-premature-call",
        "broker",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "read_record",
                "arguments": {"recordId": "42"}
            }
        }),
    );
    assert!(
        broker.accept(&premature_call).is_err(),
        "tools/call must be refused before notifications/initialized and tools/list complete"
    );
}
