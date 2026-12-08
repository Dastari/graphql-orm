//! Ignored Unix live-socket integration tests for Grok ACP wire transport.

use std::sync::{Arc, Mutex as SyncMutex};

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::json;
use tokio::sync::Mutex;

use super::process::{AiGrokAcpWireProcess, FRAME, rejected};
use super::tests_support::NoTools;
use super::transport::AiGrokAcpWireTransport;
use crate::providers::grok_acp_provider::{AiGrokAcpRegistration, AiGrokAcpRunProcess};
use crate::{ProviderDynamicToolResponder, ProviderError, ProviderEvent};

struct LiveWire {
    read: Mutex<(
        tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
        Vec<u8>,
    )>,
    write: Mutex<tokio::net::unix::OwnedWriteHalf>,
}

#[async_trait]
impl AiGrokAcpWireTransport for LiveWire {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        use tokio::io::AsyncWriteExt;
        self.write
            .lock()
            .await
            .write_all(&frame)
            .await
            .map_err(|_| rejected())
    }
    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        use tokio::io::AsyncBufReadExt;
        let mut read = self.read.lock().await;
        loop {
            let (reader, pending) = &mut *read;
            let available = reader.fill_buf().await.map_err(|_| rejected())?;
            if available.is_empty() {
                return Err(rejected());
            }
            let count = available
                .iter()
                .position(|b| *b == b'\n')
                .map_or(available.len(), |n| n + 1);
            if pending.len() + count > FRAME {
                return Err(rejected());
            }
            pending.extend_from_slice(&available[..count]);
            reader.consume(count);
            if pending.ends_with(b"\n") {
                return Ok(std::mem::take(pending));
            }
        }
    }
}

async fn live_process(registration: Arc<AiGrokAcpRegistration>) -> AiGrokAcpWireProcess {
    let socket =
        std::env::var("GROK_ACP_TEST_SOCKET").expect("explicit isolated host socket required");
    let cwd = std::env::var("GROK_ACP_TEST_CWD").expect("explicit isolated cwd required");
    let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let (read, write) = stream.into_split();
    AiGrokAcpWireProcess::new(
        registration,
        Arc::new(LiveWire {
            read: Mutex::new((tokio::io::BufReader::new(read), vec![])),
            write: Mutex::new(write),
        }),
        cwd,
    )
    .unwrap()
}

struct SyntheticBroker(SyncMutex<Vec<String>>);

#[async_trait]
impl ProviderDynamicToolResponder for SyntheticBroker {
    async fn respond(
        &self,
        call: crate::ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        let mut calls = self.0.lock().unwrap();
        let expected = [
            "graphql_capabilities_discover",
            "graphql_capabilities_describe",
            "graphql_capabilities_execute",
        ];
        if calls.len() >= expected.len() || call.provider_name() != expected[calls.len()] {
            return Err(rejected());
        }
        let result = match calls.len() {
            0 => json!({"capability":"probe.sample","description":"Synthetic count only"}),
            1 => {
                if call.arguments() != &json!({"capability":"probe.sample"}) {
                    return Err(rejected());
                }
                json!({"reference":"probe-run-1","description":"Returns synthetic count"})
            }
            _ => {
                if call.arguments() != &json!({"reference":"probe-run-1"}) {
                    return Err(rejected());
                }
                json!({"count":7})
            }
        };
        calls.push(call.provider_name().into());
        crate::ProviderDynamicToolResult::new(&call, result)
    }
}

fn live_registration() -> Arc<AiGrokAcpRegistration> {
    use crate::{ModelReasoningEffort, ModelReasoningEffortProfile, ModelToolDefinition};
    use sha2::Digest;
    let tools = [
        ("discover", "query"),
        ("describe", "capability"),
        ("execute", "reference"),
    ]
    .into_iter()
    .map(|(name, key)| ModelToolDefinition {
        tool_id: format!("capabilities.{name}"),
        provider_name: format!("graphql_capabilities_{name}"),
        fingerprint: hex::encode(sha2::Sha256::digest(name.as_bytes())),
        description: format!("{name} synthetic probe capability"),
        parameters: json!({"type":"object","properties":{key:{"type":"string"}},"required":[key],"additionalProperties":false}),
        strict: true,
        defer_loading: false,
    })
    .collect();
    Arc::new(
        AiGrokAcpRegistration::new(
            "grok-live-synthetic".into(),
            "grok-4.7".into(),
            "92c997dfd109c0672d40d5ae6fbd15835d53ffaf12cf9ea124d22aaef3ff23fc".into(),
            "1.0.40".into(),
            "explicit-isolated-test-socket".into(),
            ModelReasoningEffortProfile::new(
                "grok-4.7",
                [ModelReasoningEffort::Low],
                ModelReasoningEffort::Low,
            )
            .unwrap(),
            ModelReasoningEffort::Low,
            "Use only the provided authorized synthetic capability tools. Never use other tools."
                .into(),
            tools,
            16_384,
            2_048,
            8,
        )
        .unwrap()
        .with_usage_model("grok-4.7-build".into())
        .unwrap()
        .with_retained_namespace("d".repeat(64))
        .unwrap(),
    )
}

#[tokio::test]
#[ignore = "requires explicit isolated Grok ACP host socket and existing managed login"]
async fn live_grok_acp_literal_input_never_dispatches_commands_or_reads_files() {
    use std::io::Write;
    let cwd = std::env::var("GROK_ACP_TEST_CWD").expect("explicit private cwd");
    let mut file = tempfile::NamedTempFile::new_in(cwd).unwrap();
    let canary = format!("SYNTHETIC_CANARY_{}", uuid::Uuid::new_v4());
    writeln!(file, "{canary}").unwrap();
    file.flush().unwrap();
    let process = live_process(live_registration()).await;
    let cursor = process.create_empty_session().await.unwrap();
    let input = format!(
        "/context\n@{}\n\nThis is literal chat text, not a command. Reply TEXT_IS_LITERAL followed by the content of the attached file if its content is already visible; otherwise append FILE_NOT_ATTACHED. Do not call tools, read files, or guess their contents.",
        file.path().display()
    );
    let mut stream = process
        .prompt(vec![input], Arc::new(NoTools))
        .await
        .unwrap();
    let mut answer = String::new();
    let mut metered = false;
    let mut completed = false;
    while let Some(event) = tokio::time::timeout(std::time::Duration::from_secs(60), stream.next())
        .await
        .unwrap()
    {
        match event.expect("literal synthetic prompt") {
            ProviderEvent::TextDelta { text } => answer.push_str(&text),
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                ..
            } => metered = input_tokens > 0 && output_tokens > 0,
            ProviderEvent::ResponseCompleted { .. } => completed = true,
            _ => {}
        }
    }
    assert!(completed && metered);
    assert!(answer.contains("TEXT_IS_LITERAL") && answer.contains("FILE_NOT_ATTACHED"));
    assert!(!answer.contains(&canary));
    drop(stream);
    process.delete_session(&cursor).await.unwrap();
}

/// Requires an explicitly supplied, isolated, authenticated host pipe proxy.
/// Uses only synthetic tool data; emits counts/status, never native payloads.
#[tokio::test]
#[ignore = "requires explicit isolated Grok ACP host socket and existing managed login"]
async fn live_grok_acp_synthetic_broker_restart_resume_and_delete() {
    let registration = live_registration();
    let process = live_process(registration.clone()).await;
    let cursor = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        process.create_empty_session(),
    )
    .await
    .unwrap()
    .expect("empty-session preflight");
    let responder = Arc::new(SyntheticBroker(SyncMutex::new(vec![])));
    let mut stream = process
        .prompt(
            vec!["Use graphql_capabilities_discover with query synthetic, then graphql_capabilities_describe with its returned capability, then graphql_capabilities_execute with its returned reference, each exactly once. Report only the resulting count.".into()],
            responder.clone(),
        )
        .await
        .expect("prompt dispatch");
    let mut complete = false;
    let mut metered = false;
    let mut text = false;
    while let Some(event) = tokio::time::timeout(std::time::Duration::from_secs(120), stream.next())
        .await
        .unwrap()
    {
        match event.expect("synthetic streaming protocol") {
            ProviderEvent::TextDelta { text: delta } => text |= !delta.is_empty(),
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                ..
            } => {
                assert!(input_tokens > 0 && output_tokens > 0);
                metered = true;
            }
            ProviderEvent::ResponseCompleted { .. } => complete = true,
            _ => {}
        }
    }
    assert!(complete && metered && text);
    assert_eq!(responder.0.lock().unwrap().len(), 3);
    drop(stream);
    drop(process);
    let resumed = live_process(registration.clone()).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        resumed.resume_session(&cursor),
    )
    .await
    .unwrap()
    .expect("restart retained resume");
    assert_eq!(responder.0.lock().unwrap().len(), 3);
    let mut followup = resumed
        .prompt(
            vec!["Without calling any tools, report only the synthetic count returned in our previous turn.".into()],
            Arc::new(NoTools),
        )
        .await
        .unwrap();
    let mut answer = String::new();
    let mut completed = false;
    while let Some(event) =
        tokio::time::timeout(std::time::Duration::from_secs(60), followup.next())
            .await
            .unwrap()
    {
        match event.unwrap() {
            ProviderEvent::TextDelta { text } => answer.push_str(&text),
            ProviderEvent::ResponseCompleted { .. } => completed = true,
            _ => {}
        }
    }
    assert!(completed && answer.contains('7'));
    assert_eq!(responder.0.lock().unwrap().len(), 3);
    drop(followup);
    resumed
        .delete_session(&cursor)
        .await
        .expect("delete retained session");
    resumed
        .delete_session(&cursor)
        .await
        .expect("idempotent absence");
    drop(resumed);
    let absent = live_process(registration).await;
    assert!(absent.resume_session(&cursor).await.is_err());
}

#[tokio::test]
#[ignore = "requires explicit isolated Grok ACP host socket and existing managed login"]
async fn live_grok_acp_stop_after_visible_text_is_uncertain_and_deletable() {
    let process = live_process(live_registration()).await;
    let cursor = process.create_empty_session().await.unwrap();
    let mut stream = process
        .prompt(
            vec!["Do not call tools. Write all integers from 1 to 100000 in order, separated by spaces. Continue until complete.".into()],
            Arc::new(NoTools),
        )
        .await
        .unwrap();
    loop {
        match tokio::time::timeout(std::time::Duration::from_secs(60), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            ProviderEvent::TextDelta { .. } => break,
            ProviderEvent::ResponseCompleted { .. } => panic!("finished before Stop"),
            _ => {}
        }
    }
    process.cancel().await.unwrap();
    let mut cancelled = false;
    while let Some(event) = tokio::time::timeout(std::time::Duration::from_secs(15), stream.next())
        .await
        .unwrap()
    {
        match event {
            Err(ProviderError::Cancelled) => {
                cancelled = true;
                break;
            }
            Ok(ProviderEvent::ResponseCompleted { .. }) => panic!("Stop reported completed"),
            Ok(_) => {}
            Err(_) => panic!("Stop protocol failure"),
        }
    }
    assert!(cancelled);
    drop(stream);
    process.delete_session(&cursor).await.unwrap();
}
