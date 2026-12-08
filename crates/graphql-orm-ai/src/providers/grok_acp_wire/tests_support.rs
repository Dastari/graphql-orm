//! Shared wire test doubles, fixtures, and SQLite process factories.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex as SyncMutex};

use async_trait::async_trait;
use serde_json::{Value, json};

#[cfg(feature = "sqlite")]
use super::process::SERVER;
use super::process::{AiGrokAcpWireProcess, rejected};
use super::transport::AiGrokAcpWireTransport;
#[cfg(feature = "sqlite")]
use crate::providers::grok_acp_provider::AiGrokAcpRegistration;
use crate::{ProviderDynamicToolResponder, ProviderError};

pub(super) struct Wire {
    pub(super) reads: SyncMutex<VecDeque<Value>>,
    pub(super) writes: SyncMutex<Vec<Value>>,
}

#[async_trait]
impl AiGrokAcpWireTransport for Wire {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        self.writes
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&frame).unwrap());
        Ok(())
    }
    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        let value = self
            .reads
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(rejected)?;
        let mut bytes = serde_json::to_vec(&value).unwrap();
        bytes.push(b'\n');
        Ok(bytes)
    }
}

#[cfg(feature = "sqlite")]
pub(crate) struct ExecutorWireFactory {
    pub stationarity: bool,
    pub invalid_first: bool,
}

#[async_trait]
#[cfg(feature = "sqlite")]
impl crate::providers::grok_acp_provider::AiGrokAcpProcessFactory for ExecutorWireFactory {
    fn admits(&self, _: &AiGrokAcpRegistration) -> bool {
        true
    }
    async fn launch(
        &self,
        registration: Arc<AiGrokAcpRegistration>,
    ) -> Result<crate::providers::grok_acp_provider::AiGrokAcpLaunchedProcess, ProviderError> {
        let mut reads = new_session_reads();
        let sdk = |id, method, params| json!({"jsonrpc":"2.0","id":id,"method":"_x.ai/mcp/sdk_call","params":{"serverId":SERVER,"message":{"jsonrpc":"2.0","id":id,"method":method,"params":params}}});
        reads.push(sdk(
            100,
            "initialize",
            json!({"protocolVersion":"2025-11-25"}),
        ));
        reads.push(sdk(101, "tools/list", json!({})));
        for id in 102..105 {
            reads.push(sdk(id,"tools/call",json!({"name":registration.tools()[0].provider_name,"arguments":if self.invalid_first && id == 102 { json!({"recordId":false}) } else { json!({"recordId":"54"}) }})));
            reads.push(retrying(1));
        }
        let aggregate = json!({"inputTokens":29390,"outputTokens":3000,"totalTokens":32390,"cachedReadTokens":17152,"cacheCreationTokens":0,"reasoningTokens":25,"modelCalls":5,"numTurns":5,"modelUsage":{"grok-4.7-build":{"inputTokens":29390,"outputTokens":3000,"totalTokens":32390,"cachedReadTokens":17152,"cacheCreationTokens":0,"reasoningTokens":25,"modelCalls":5}}});
        let mut terminal = json!({"stopReason":"end_turn","_meta":{"usage":aggregate}});
        if self.stationarity {
            terminal["_meta"]["cancellationCategory"] = json!("action_stationarity");
        }
        reads.push(response(9, terminal));
        let wire = Arc::new(Wire {
            reads: SyncMutex::new(reads.into()),
            writes: SyncMutex::new(vec![]),
        });
        let process = AiGrokAcpWireProcess::new(registration, wire, "/private/empty".into())?;
        Ok(
            crate::providers::grok_acp_provider::AiGrokAcpLaunchedProcess::new(
                Arc::new(process),
                || {},
            ),
        )
    }
}

/// Launches real wire processes that answer one prompt with a text-free
/// terminal, and keeps every transport so a test can read the frames
/// that were written. The first process creates the session; each later
/// one resumes it.
#[cfg(feature = "sqlite")]
#[derive(Default)]
pub(crate) struct ReferenceWireFactory {
    wires: SyncMutex<Vec<Arc<Wire>>>,
}

#[cfg(feature = "sqlite")]
impl ReferenceWireFactory {
    /// The decoded text of every `session/prompt` frame written so far,
    /// one entry per frame.
    pub(crate) fn prompts(&self) -> Vec<String> {
        self.wires
            .lock()
            .unwrap()
            .iter()
            .flat_map(|wire| wire.writes.lock().unwrap().clone())
            .filter(|frame| frame["method"] == "session/prompt")
            .map(|frame| {
                frame["params"]["prompt"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|block| {
                        let literal = block["text"].as_str().unwrap();
                        serde_json::from_str::<String>(literal.split_once('\n').unwrap().1).unwrap()
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .collect()
    }
    /// Every frame written so far, as text.
    pub(crate) fn frames(&self) -> String {
        let processes = self.wires.lock().unwrap().len();
        (0..processes)
            .map(|process| self.process_frames(process))
            .collect::<Vec<_>>()
            .join("\n")
    }
    /// Every frame the `process`-th launched process wrote, as text.
    pub(crate) fn process_frames(&self, process: usize) -> String {
        self.wires.lock().unwrap()[process]
            .writes
            .lock()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[async_trait]
#[cfg(feature = "sqlite")]
impl crate::providers::grok_acp_provider::AiGrokAcpProcessFactory for ReferenceWireFactory {
    fn admits(&self, _: &AiGrokAcpRegistration) -> bool {
        true
    }
    async fn launch(
        &self,
        registration: Arc<AiGrokAcpRegistration>,
    ) -> Result<crate::providers::grok_acp_provider::AiGrokAcpLaunchedProcess, ProviderError> {
        let terminal = json!({"stopReason":"end_turn","_meta":{"usage":usage()}});
        let reads = if self.wires.lock().unwrap().is_empty() {
            // The run's first process creates the session.
            let mut reads = new_session_reads();
            reads.push(response(9, terminal));
            reads
        } else {
            // A later process resumes the same cursor. Grok replays the
            // session's history as notifications, which are discarded.
            let mut reads = initialization();
            reads.extend([
                update("agent_message_chunk", "completed earlier"),
                response(3, config()),
                response(4, terminal),
            ]);
            reads
        };
        let wire = Arc::new(Wire {
            reads: SyncMutex::new(reads.into()),
            writes: SyncMutex::new(vec![]),
        });
        self.wires.lock().unwrap().push(wire.clone());
        let process = AiGrokAcpWireProcess::new(registration, wire, "/private/empty".into())?;
        Ok(
            crate::providers::grok_acp_provider::AiGrokAcpLaunchedProcess::new(
                Arc::new(process),
                || {},
            ),
        )
    }
}

pub(super) struct NoTools;

#[async_trait]
impl ProviderDynamicToolResponder for NoTools {
    async fn respond(
        &self,
        _: crate::ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        panic!("history or unoffered tool executed")
    }
}

pub(super) fn response(id: u64, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

pub(super) fn initialization() -> Vec<Value> {
    vec![
        response(
            1,
            json!({"protocolVersion":1,"_meta":{"x.ai/mcp/sdk":true},"agentCapabilities":{"loadSession":true},"authMethods":[{"id":"cached_token"}]}),
        ),
        response(2, json!({})),
    ]
}

pub(super) fn config() -> Value {
    json!({"models":{"currentModelId":"grok-4.7"},"configOptions":[{"id":"model","currentValue":"grok-4.7"},{"id":"reasoning_effort","currentValue":"low"}]})
}

pub(super) fn fixture(reads: Vec<Value>) -> (AiGrokAcpWireProcess, Arc<Wire>) {
    let wire = Arc::new(Wire {
        reads: SyncMutex::new(reads.into()),
        writes: SyncMutex::new(vec![]),
    });
    let process = AiGrokAcpWireProcess::new(
        Arc::new(crate::providers::grok_acp_provider::tests::registration()),
        wire.clone(),
        "/private/empty".into(),
    )
    .unwrap();
    (process, wire)
}

pub(super) fn usage() -> Value {
    json!({"inputTokens":100,"outputTokens":20,"totalTokens":120,"cachedReadTokens":10,"cacheCreationTokens":0,"reasoningTokens":5,"modelCalls":1,"numTurns":1,"modelUsage":{"grok-4.7-build":{"inputTokens":100,"outputTokens":20,"totalTokens":120,"cachedReadTokens":10,"cacheCreationTokens":0,"reasoningTokens":5,"modelCalls":1}}})
}

pub(super) fn update(kind: &str, text: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session-1","update":{"sessionUpdate":kind,"content":{"type":"text","text":text}}}})
}

pub(super) fn new_session_reads() -> Vec<Value> {
    let mut reads = initialization();
    reads.extend([
        response(3, json!({"sessionId":"session-1"})),
        response(4, config()),
        response(5, config()),
        response(6, json!({"success":true})),
        response(7, json!({})),
        response(8, config()),
    ]);
    reads
}

pub(super) fn retry_update(fields: Value) -> Value {
    let mut update = fields;
    update["sessionUpdate"] = json!("retry_state");
    json!({"jsonrpc":"2.0","method":"_x.ai/session_notification",
        "params":{"sessionId":"session-1","update":update}})
}

pub(super) fn retrying(attempt: u32) -> Value {
    retry_update(json!({"type":"retrying","attempt":attempt,"max_retries":3,
        "reason":"synthetic private provider detail", "error_type":"api"}))
}
