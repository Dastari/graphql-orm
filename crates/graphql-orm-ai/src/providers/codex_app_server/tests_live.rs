//! Opt-in live Codex binary and protocol schema tests.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;

use super::constants::{MAXIMUM_FRAME_BYTES, MAXIMUM_THREAD_STATE_INDEX_PAGES};
use super::tests::{bootstrap_instructions, dynamic_model_request, dynamic_tool};
use super::validation::{nested_reference, valid_reference};
use super::{
    AiCodexAppServerInbound, AiCodexAppServerLaunchProfile, AiCodexAppServerModelToolMode,
    AiCodexAppServerProtocolActor, AiCodexAppServerTurnInput,
};
use crate::{
    ModelBuiltinTool, ModelInputBlock, ModelReasoningEffort, ModelWebSearchDomainPolicy,
    ProviderDynamicToolCall, ProviderDynamicToolResponder, ProviderDynamicToolResult,
    ProviderError,
};

struct LiveCodexProcess {
    child: Child,
    stdin: ChildStdin,
    frames: Receiver<Vec<u8>>,
    reader: Option<JoinHandle<()>>,
}

impl LiveCodexProcess {
    fn launch(executable: &str, root: PathBuf) -> Self {
        Self::launch_with_profile(
            executable,
            root,
            AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
                AiCodexAppServerModelToolMode::Direct,
            )
            .expect("direct-tool live profile should validate"),
        )
    }

    fn launch_with_profile(
        executable: &str,
        root: PathBuf,
        profile: AiCodexAppServerLaunchProfile,
    ) -> Self {
        assert!(root.is_absolute());
        assert!(root.is_dir());
        let mut command = Command::new(executable);
        command.args(profile.codex_arguments());
        let mut child = command
            .env_clear()
            .env("CODEX_HOME", &root)
            .env("HOME", &root)
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("reviewed Codex app-server should launch");
        let stdin = child.stdin.take().expect("stdin should be piped");
        let stdout = child.stdout.take().expect("stdout should be piped");
        let (sender, frames) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else {
                    break;
                };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            frames,
            reader: Some(reader),
        }
    }

    fn send(&mut self, frame: &[u8]) {
        self.stdin
            .write_all(frame)
            .expect("protocol frame should write");
        self.stdin.flush().expect("protocol frame should flush");
    }

    fn receive(&self) -> Vec<u8> {
        self.frames
            .recv_timeout(Duration::from_secs(10))
            .expect("app-server should answer within the live-test bound")
    }
}

impl Drop for LiveCodexProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

struct LiveDynamicResponder;

#[async_trait]
impl ProviderDynamicToolResponder for LiveDynamicResponder {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        let expected = dynamic_tool();
        if call.tool_id() != expected.tool_id
            || call.provider_name() != expected.provider_name
            || call.tool_fingerprint() != expected.fingerprint
            || call.arguments() != &json!({"Limit": 3})
        {
            return Err(ProviderError::Rejected);
        }
        ProviderDynamicToolResult::new(&call, json!({"count": 3}))
    }
}

/// Opt-in, content-discarding repeated-delete check. Use a synthetic absent
/// cursor and a disposable home only; this sends no model turn.
#[test]
#[ignore = "requires a Codex binary, disposable home and synthetic absent thread cursor"]
fn live_codex_cleanup_confirms_absence_after_rejected_delete() {
    fn peer() -> (LiveCodexProcess, AiCodexAppServerProtocolActor) {
        let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_BIN").unwrap();
        let home = PathBuf::from(std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_HOME").unwrap());
        assert!(PathBuf::from(&executable).is_absolute());
        let mut process = LiveCodexProcess::launch(&executable, home);
        let mut actor = AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).unwrap();
        process.send(
            &actor
                .initialize_with_dynamic_tools(
                    "graphql_orm_ai_cleanup_test",
                    "Cleanup test",
                    "0.121.0",
                )
                .unwrap(),
        );
        let mut initialized = false;
        for _ in 0..4 {
            match actor.accept(&process.receive()).unwrap() {
                AiCodexAppServerInbound::Response {
                    method: "initialize",
                    ..
                } => {
                    initialized = true;
                    break;
                }
                AiCodexAppServerInbound::RemoteControlDisabled => {}
                _ => panic!("unexpected initialization outcome"),
            }
        }
        assert!(initialized);
        process.send(&actor.initialized().unwrap());
        (process, actor)
    }
    let cursor = crate::AiProviderSessionCursor::new(
        "codex.app_server.thread.v2",
        std::env::var("GRAPHQL_ORM_AI_CODEX_ABSENT_THREAD").unwrap(),
    )
    .unwrap();
    let (mut process, mut actor) = peer();
    process.send(&actor.delete_thread(&cursor).unwrap());
    let frame = loop {
        let frame = process.receive();
        if serde_json::from_slice::<Value>(&frame)
            .unwrap()
            .get("id")
            .is_some()
        {
            break frame;
        }
    };
    assert!(
        actor.accept(&frame).is_err(),
        "use a known absent synthetic thread to exercise rejected deletion"
    );
    drop(process);
    let (mut process, mut actor) = peer();
    process.send(&actor.begin_thread_absence_confirmation(&cursor).unwrap());
    let started = std::time::Instant::now();
    for _ in 0..MAXIMUM_THREAD_STATE_INDEX_PAGES + 4 {
        assert!(started.elapsed() < Duration::from_secs(30));
        match actor.accept(&process.receive()).unwrap() {
            AiCodexAppServerInbound::ThreadAbsenceScanContinue => {
                process.send(&actor.continue_thread_absence_confirmation().unwrap())
            }
            AiCodexAppServerInbound::ThreadAbsenceConfirmed => return,
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            _ => panic!("absence was not authoritatively confirmed"),
        }
    }
    panic!("absence scan did not converge within its bound");
}

#[test]
#[ignore = "requires the reviewed Codex CLI 0.147.0 binary"]
fn generated_codex_0147_schema_places_effort_only_on_turn_start() {
    let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_0147_BIN")
        .expect("set GRAPHQL_ORM_AI_CODEX_0147_BIN to the reviewed absolute binary path");
    assert!(PathBuf::from(&executable).is_absolute());
    let version = Command::new(&executable)
        .arg("--version")
        .env_clear()
        .output()
        .expect("reviewed Codex version should execute");
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout)
            .expect("version should be UTF-8")
            .trim(),
        "codex-cli 0.147.0"
    );
    let output =
        std::env::temp_dir().join(format!("graphql-orm-ai-codex-schema-{}", Uuid::new_v4()));
    std::fs::create_dir(&output).expect("unique schema output directory should create");
    let status = Command::new(&executable)
        .args(["app-server", "generate-json-schema", "--out"])
        .arg(&output)
        .env_clear()
        .status()
        .expect("reviewed Codex schema generator should execute");
    assert!(status.success());
    let schema: Value = serde_json::from_slice(
        &std::fs::read(output.join("v2/TurnStartParams.json"))
            .expect("generated TurnStartParams schema should exist"),
    )
    .expect("generated TurnStartParams schema should be JSON");
    assert_eq!(
        schema.pointer("/definitions/ReasoningEffort/type"),
        Some(&json!("string"))
    );
    assert_eq!(
        schema.pointer("/definitions/ReasoningEffort/minLength"),
        Some(&json!(1))
    );
    assert_eq!(
        schema.pointer("/properties/effort/anyOf/0/$ref"),
        Some(&json!("#/definitions/ReasoningEffort"))
    );
    assert!(
        schema
            .pointer("/properties/effort/description")
            .and_then(Value::as_str)
            .is_some_and(|description| description.contains("this turn and subsequent turns"))
    );
    assert!(
        !schema["required"]
            .as_array()
            .expect("required set should be an array")
            .contains(&json!("effort"))
    );
    std::fs::remove_dir_all(&output).expect("temporary schema directory should remove");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a reviewed Codex CLI 0.147.0 binary and disposable configured home"]
async fn live_codex_0147_bound_first_turn_then_later_resume_uses_strict_actor() {
    let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_0147_BIN")
        .expect("set GRAPHQL_ORM_AI_CODEX_0147_BIN to the reviewed absolute binary path");
    assert!(PathBuf::from(&executable).is_absolute());
    let version = Command::new(&executable)
        .arg("--version")
        .env_clear()
        .output()
        .expect("reviewed Codex version should execute");
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout)
            .expect("version should be UTF-8")
            .trim(),
        "codex-cli 0.147.0"
    );

    let configured_home = PathBuf::from(
        std::env::var_os("GRAPHQL_ORM_AI_CODEX_0147_HOME")
            .expect("set GRAPHQL_ORM_AI_CODEX_0147_HOME to a disposable configured home"),
    );
    let mut process = LiveCodexProcess::launch(&executable, configured_home.clone());
    let mut actor =
        AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).expect("actor should validate");
    process.send(
        &actor
            .initialize_with_dynamic_tools(
                "graphql_orm_ai_live_test",
                "GraphQL ORM AI live test",
                "0.147.0",
            )
            .expect("initialize should encode"),
    );
    loop {
        match actor
            .accept(&process.receive())
            .expect("initialization frame should be strictly admitted")
        {
            AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            } => break,
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            other => panic!("unexpected initialization frame: {other:?}"),
        }
    }
    process.send(
        &actor
            .initialized()
            .expect("initialized notification should encode"),
    );
    process.send(
        &actor
            .start_persistent_empty_thread(
                "gpt-5.4",
                ModelReasoningEffort::High,
                &bootstrap_instructions(),
                &[dynamic_tool()],
            )
            .expect("persistent thread start should encode"),
    );

    let mut response_thread_id = None;
    let mut notification_thread_id = None;
    for _ in 0..8 {
        let frame = process.receive();
        let inbound = actor.accept(&frame).unwrap_or_else(|error| {
            let envelope: Value = serde_json::from_slice(&frame)
                .expect("rejected live frame should remain valid JSON");
            let keys = envelope
                .as_object()
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            panic!(
                "thread lifecycle frame was rejected: {error:?}; method={:?}; keys={keys:?}",
                envelope.get("method").and_then(Value::as_str),
            );
        });
        match inbound {
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            AiCodexAppServerInbound::Response {
                method: "thread/start",
                result,
                ..
            } => {
                response_thread_id = Some(
                    nested_reference(&result, "thread", "id")
                        .expect("response thread should be valid")
                        .to_owned(),
                );
            }
            AiCodexAppServerInbound::Notification { method, params }
                if method == "thread/started" =>
            {
                notification_thread_id = Some(
                    nested_reference(&params, "thread", "id")
                        .expect("notification thread should be valid")
                        .to_owned(),
                );
            }
            other => panic!("unexpected thread lifecycle frame: {other:?}"),
        }
        if response_thread_id.is_some() && notification_thread_id.is_some() {
            break;
        }
    }
    assert_eq!(response_thread_id, notification_thread_id);
    let thread_id = response_thread_id.expect("both thread lifecycle frames should arrive");
    let cursor = crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id)
        .expect("live thread cursor should validate");
    let mut live_request = dynamic_model_request();
    live_request.model = "gpt-5.4".to_owned();
    live_request.instructions.clear();
    live_request.reasoning_effort = ModelReasoningEffort::High;
    live_request.input = vec![ModelInputBlock::Text {
        text: "Call inventory_count exactly once with Limit set to 3, then report the count."
            .to_owned(),
    }];
    live_request.maximum_output_tokens = Some(128);
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
        live_request,
        &bootstrap_instructions(),
    )
    .expect("live retained dynamic input should validate");

    let first_turn = actor
        .start_turn(cursor.expose_to_provider_adapter(), &input)
        .expect("newly bound thread should start its first turn without resume");
    let first_turn_json: Value =
        serde_json::from_slice(&first_turn).expect("first turn should be JSON");
    assert_eq!(
        first_turn_json.pointer("/params/effort"),
        Some(&json!("high"))
    );
    process.send(&first_turn);
    let mut turn_response_observed = false;
    let mut turn_started_observed = false;
    let mut turn_completed_observed = false;
    let mut dynamic_tool_calls = 0;
    for _ in 0..64 {
        let frame = process.receive();
        let inbound = actor.accept(&frame).unwrap_or_else(|error| {
            let envelope: Value = serde_json::from_slice(&frame)
                .expect("rejected turn frame should remain valid JSON");
            let params_keys = envelope
                .get("params")
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let item = envelope.pointer("/params/item");
            let item_keys = item
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            panic!(
                "retained turn frame was rejected: {error:?}; id_is_unsigned={}; method={:?}; params_keys={params_keys:?}; active_thread_matches={}; active_turn_matches={}; started_dynamic_call_count={}; item_type={:?}; item_keys={item_keys:?}",
                envelope.get("id").and_then(Value::as_u64).is_some(),
                envelope.get("method").and_then(Value::as_str),
                envelope.pointer("/params/threadId").and_then(Value::as_str)
                    == actor.active_thread_id.as_deref(),
                envelope.pointer("/params/turnId").and_then(Value::as_str)
                    == actor.active_turn_id.as_deref(),
                actor.started_dynamic_calls.len(),
                item.and_then(|item| item.get("type")).and_then(Value::as_str),
            );
        });
        match inbound {
            AiCodexAppServerInbound::Response {
                method: "turn/start",
                ..
            } => turn_response_observed = true,
            AiCodexAppServerInbound::Notification { method, .. } if method == "turn/started" => {
                turn_started_observed = true;
            }
            AiCodexAppServerInbound::Notification { method, .. } if method == "turn/completed" => {
                turn_completed_observed = true;
            }
            AiCodexAppServerInbound::DynamicToolCall {
                request_id, call, ..
            } => {
                dynamic_tool_calls += 1;
                let result = LiveDynamicResponder
                    .respond(call)
                    .await
                    .expect("live responder should bind to the exact canonical call");
                process.send(
                    &actor
                        .dynamic_tool_response(request_id, &result)
                        .expect("live dynamic response should encode"),
                );
            }
            AiCodexAppServerInbound::DynamicToolLifecycle { .. } => {}
            AiCodexAppServerInbound::RuntimeWarning => {}
            AiCodexAppServerInbound::ReasoningLifecycle { .. } => {}
            AiCodexAppServerInbound::Notification { .. } => {}
            other => panic!("unexpected retained turn frame: {other:?}"),
        }
        if turn_completed_observed {
            break;
        }
    }
    assert!(turn_response_observed);
    assert!(turn_started_observed);
    assert!(turn_completed_observed);
    assert_eq!(dynamic_tool_calls, 1);

    drop(process);
    let mut process = LiveCodexProcess::launch(&executable, configured_home);
    let mut actor = AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES)
        .expect("resume actor should validate");
    process.send(
        &actor
            .initialize_with_dynamic_tools(
                "graphql_orm_ai_live_test",
                "GraphQL ORM AI live test",
                "0.147.0",
            )
            .expect("resume initialize should encode"),
    );
    loop {
        match actor
            .accept(&process.receive())
            .expect("resume initialization frame should be admitted")
        {
            AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            } => break,
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            other => panic!("unexpected resume initialization frame: {other:?}"),
        }
    }
    process.send(
        &actor
            .initialized()
            .expect("resume initialized notification should encode"),
    );
    process.send(
        &actor
            .resume_thread(&cursor, &input)
            .expect("later process should resume the committed thread"),
    );
    let mut resume_response_observed = false;
    let mut resume_notification_observed = false;
    for _ in 0..8 {
        let frame = process
            .frames
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|error| {
                panic!(
                    "resume lifecycle timed out: {error:?}; response_observed={resume_response_observed}; notification_observed={resume_notification_observed}; phase={:?}",
                    actor.thread_lifecycle_phase,
                )
            });
        let inbound = actor.accept(&frame).unwrap_or_else(|error| {
            let envelope: Value = serde_json::from_slice(&frame)
                .expect("rejected resume frame should remain valid JSON");
            let keys = envelope
                .as_object()
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let params_keys = envelope
                .get("params")
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let thread_matches = envelope
                .pointer("/params/threadId")
                .and_then(Value::as_str)
                == Some(cursor.expose_to_provider_adapter());
            let usage_keys = envelope
                .pointer("/params/tokenUsage")
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let last_keys = envelope
                .pointer("/params/tokenUsage/last")
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let total_keys = envelope
                .pointer("/params/tokenUsage/total")
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let turn_valid = envelope
                .pointer("/params/turnId")
                .and_then(Value::as_str)
                .is_some_and(valid_reference);
            panic!(
                "later resume frame was rejected: {error:?}; method={:?}; keys={keys:?}; params_keys={params_keys:?}; thread_matches={thread_matches}; turn_valid={turn_valid}; usage_keys={usage_keys:?}; last_keys={last_keys:?}; total_keys={total_keys:?}; phase={:?}; snapshot_observed={}",
                envelope.get("method").and_then(Value::as_str),
                actor.thread_lifecycle_phase,
                actor.retained_usage_snapshot_observed,
            );
        });
        match inbound {
            AiCodexAppServerInbound::Response {
                method: "thread/resume",
                result,
                ..
            } => {
                assert_eq!(
                    nested_reference(&result, "thread", "id")
                        .expect("resume response thread should validate"),
                    cursor.expose_to_provider_adapter()
                );
                resume_response_observed = true;
            }
            AiCodexAppServerInbound::Notification { method, params }
                if method == "thread/started" =>
            {
                assert_eq!(
                    nested_reference(&params, "thread", "id")
                        .expect("resume notification thread should validate"),
                    cursor.expose_to_provider_adapter()
                );
                resume_notification_observed = true;
            }
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            AiCodexAppServerInbound::RetainedResumeUsageSnapshot => {
                resume_notification_observed = true;
            }
            other => panic!("unexpected later resume frame: {other:?}"),
        }
        if resume_response_observed && resume_notification_observed {
            break;
        }
    }
    assert!(resume_response_observed && resume_notification_observed);

    let second_turn = actor
        .start_turn(cursor.expose_to_provider_adapter(), &input)
        .expect("resumed thread should start a second turn");
    let second_turn_json: Value =
        serde_json::from_slice(&second_turn).expect("second turn should be JSON");
    assert_eq!(
        second_turn_json.pointer("/params/effort"),
        Some(&json!("high"))
    );
    process.send(&second_turn);
    let mut second_completed = false;
    let mut second_dynamic_tool_calls = 0;
    for _ in 0..64 {
        match actor
            .accept(&process.receive())
            .expect("second turn frame should be admitted")
        {
            AiCodexAppServerInbound::DynamicToolCall {
                request_id, call, ..
            } => {
                second_dynamic_tool_calls += 1;
                let result = LiveDynamicResponder
                    .respond(call)
                    .await
                    .expect("resumed responder should bind to the exact canonical call");
                process.send(
                    &actor
                        .dynamic_tool_response(request_id, &result)
                        .expect("second dynamic response should encode"),
                );
            }
            AiCodexAppServerInbound::Notification { method, .. } if method == "turn/completed" => {
                second_completed = true
            }
            AiCodexAppServerInbound::Response { .. }
            | AiCodexAppServerInbound::Notification { .. }
            | AiCodexAppServerInbound::DynamicToolLifecycle { .. }
            | AiCodexAppServerInbound::RuntimeWarning
            | AiCodexAppServerInbound::ReasoningLifecycle { .. } => {}
            other => panic!("unexpected second turn frame: {other:?}"),
        }
        if second_completed {
            break;
        }
    }
    assert!(second_completed);
    assert_eq!(second_dynamic_tool_calls, 1);

    process.send(
        &actor
            .delete_thread(&cursor)
            .expect("live readiness thread delete should encode"),
    );
    let mut delete_response_observed = false;
    for _ in 0..4 {
        let frame = process.receive();
        let inbound = actor.accept(&frame).unwrap_or_else(|error| {
            let envelope: Value = serde_json::from_slice(&frame)
                .expect("rejected delete frame should remain valid JSON");
            let keys = envelope
                .as_object()
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            panic!(
                "delete frame was rejected: {error:?}; method={:?}; keys={keys:?}",
                envelope.get("method").and_then(Value::as_str),
            );
        });
        match inbound {
            AiCodexAppServerInbound::Response {
                method: "thread/delete",
                ..
            } => delete_response_observed = true,
            other => panic!("unexpected delete frame: {other:?}"),
        }
        if delete_response_observed {
            break;
        }
    }
    assert!(delete_response_observed);
}

/// Writes one raw peer frame for later shape review. Only the disposable
/// path the operator names receives it; nothing is logged otherwise.
fn record_live_frame(log: &mut Option<std::fs::File>, frame: &[u8]) {
    if let Some(log) = log {
        log.write_all(frame).expect("frame log should write");
        log.write_all(b"\n").expect("frame log should write");
    }
}

/// Real read-only turn through the strict actor on any installed Codex.
///
/// Reasoning is the assertion: a prompt that emits none proves nothing about
/// the lifecycle frames, so the test fails rather than passing vacuously.
///
/// ```text
/// GRAPHQL_ORM_AI_CODEX_LIVE_BIN=/absolute/path/to/codex
/// GRAPHQL_ORM_AI_CODEX_LIVE_HOME=/absolute/path/to/disposable/home
/// GRAPHQL_ORM_AI_CODEX_LIVE_MODEL=<model>          # required
/// GRAPHQL_ORM_AI_CODEX_LIVE_SCENARIO=reasoning     # or read_state, dynamic, web_search, sleep
/// GRAPHQL_ORM_AI_CODEX_LIVE_FRAME_LOG=/absolute/path/frames.jsonl  # optional, disabled for read_state
/// ```
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires an installed Codex CLI and a disposable configured home"]
async fn live_codex_turn_reaches_authoritative_completion_through_strict_actor() {
    let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_BIN")
        .expect("set GRAPHQL_ORM_AI_CODEX_LIVE_BIN to an absolute binary path");
    assert!(PathBuf::from(&executable).is_absolute());
    let configured_home = PathBuf::from(
        std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_HOME")
            .expect("set GRAPHQL_ORM_AI_CODEX_LIVE_HOME to a disposable configured home"),
    );
    let model = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_MODEL")
        .expect("set GRAPHQL_ORM_AI_CODEX_LIVE_MODEL to a model the account can use");
    let scenario = std::env::var("GRAPHQL_ORM_AI_CODEX_LIVE_SCENARIO")
        .unwrap_or_else(|_| "reasoning".to_owned());
    // Ignored payloads must never reach raw diagnostic recordings either.
    let mut frame_log = if scenario == "read_state" {
        None
    } else {
        std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_FRAME_LOG")
            .map(|path| std::fs::File::create(path).expect("frame log should be creatable"))
    };

    let mut request = dynamic_model_request();
    request.model = model;
    request.reasoning_effort = ModelReasoningEffort::Medium;
    request.maximum_output_tokens = Some(4_096);
    let reasoning_prompt = "A farmer has 17 sheep. All but 9 run away, then he buys twice as \
            many as remain and sells a third of the total. Work it out carefully and answer with \
            the final count only.";
    let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
        AiCodexAppServerModelToolMode::Direct,
    )
    .expect("direct-tool live profile should validate");
    let (profile, prompt) = match scenario.as_str() {
        "reasoning" | "read_state" => {
            request.tools = Vec::new();
            (
                AiCodexAppServerLaunchProfile::strict_text_only_v1(),
                reasoning_prompt.to_owned(),
            )
        }
        "dynamic" => (
            profile,
            "Call inventory_count exactly once with Limit set to 3, then report the count."
                .to_owned(),
        ),
        "sleep" => (
            profile,
            "Call the clock.sleep tool to wait one second before answering, then say done."
                .to_owned(),
        ),
        "web_search" => {
            request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
                domains: ModelWebSearchDomainPolicy::PublicWeb,
            }];
            request.maximum_builtin_tool_calls = Some(4);
            (
                profile.with_web_search(true),
                "Use web search to find the current stable Rust version, then state it.".to_owned(),
            )
        }
        other => panic!("unknown live scenario: {other}"),
    };
    request.input = vec![ModelInputBlock::Text { text: prompt }];
    let bootstrap = bootstrap_instructions();
    request.instructions.clear();
    let input = if request.tools.is_empty() {
        AiCodexAppServerTurnInput::try_from_retained_model_request(request, &bootstrap)
    } else {
        AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap)
    }
    .expect("live retained input should validate");

    let mut process =
        LiveCodexProcess::launch_with_profile(&executable, configured_home.clone(), profile);
    let mut actor =
        AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).expect("actor should validate");
    if scenario == "read_state" {
        actor = actor.with_ignored_read_state_notifications();
    }
    let mut initialize = actor
        .initialize_with_dynamic_tools(
            "graphql_orm_ai_live_test",
            "GraphQL ORM AI live test",
            "1.0.0",
        )
        .expect("initialize should encode");
    if scenario == "read_state" {
        // Test-only probe: production negotiation continues to suppress this
        // method. Exercise a real peer emitting the reviewed payload.
        let mut value: Value = serde_json::from_slice(&initialize).unwrap();
        value["params"]["capabilities"]["optOutNotificationMethods"]
            .as_array_mut()
            .unwrap()
            .retain(|method| method != "thread/readState/changed");
        initialize = serde_json::to_vec(&value).unwrap();
        initialize.push(b'\n');
    }
    process.send(&initialize);
    loop {
        let frame = process.receive();
        record_live_frame(&mut frame_log, &frame);
        match actor
            .accept(&frame)
            .expect("initialization frame should be strictly admitted")
        {
            AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            } => break,
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            other => panic!("unexpected initialization frame: {other:?}"),
        }
    }
    process.send(
        &actor
            .initialized()
            .expect("initialized notification should encode"),
    );
    process.send(
        &actor
            .start_persistent_empty_thread_with_web_search(
                input.model(),
                input.reasoning_effort(),
                &bootstrap,
                input.tools(),
                input.web_search(),
            )
            .expect("persistent thread start should encode"),
    );
    let mut response_thread_id = None;
    let mut notification_thread_id = None;
    for _ in 0..8 {
        let frame = process.receive();
        record_live_frame(&mut frame_log, &frame);
        match actor
            .accept(&frame)
            .expect("thread frame should be admitted")
        {
            AiCodexAppServerInbound::Response {
                method: "thread/start",
                result,
                ..
            } => {
                response_thread_id = Some(
                    nested_reference(&result, "thread", "id")
                        .expect("response thread identity should validate")
                        .to_owned(),
                );
            }
            AiCodexAppServerInbound::Notification { method, params }
                if method == "thread/started" =>
            {
                notification_thread_id = Some(
                    nested_reference(&params, "thread", "id")
                        .expect("notification thread identity should validate")
                        .to_owned(),
                );
            }
            _ => {}
        }
        if response_thread_id.is_some() && notification_thread_id.is_some() {
            break;
        }
    }
    assert_eq!(response_thread_id, notification_thread_id);
    let thread_id = response_thread_id.expect("both thread lifecycle frames should arrive");
    process.send(
        &actor
            .start_turn(&thread_id, &input)
            .expect("live turn should encode"),
    );

    let mut reasoning_completions = 0_u32;
    let mut dynamic_completions = 0_u32;
    let mut web_search_completions = 0_u32;
    let mut agent_message_completions = 0_u32;
    let mut sleep_completions = 0_u32;
    let mut turn_status = None;
    for _ in 0..4_096 {
        let frame = process
            .frames
            .recv_timeout(Duration::from_secs(180))
            .expect("app-server should finish the turn within the live-test bound");
        record_live_frame(&mut frame_log, &frame);
        let inbound = actor.accept(&frame).unwrap_or_else(|error| {
            let envelope: Value =
                serde_json::from_slice(&frame).expect("rejected frame should be JSON");
            let item = envelope.pointer("/params/item");
            panic!(
                "live frame was rejected: {error:?}; method={:?}; item_type={:?}; item_keys={:?}",
                envelope.get("method").and_then(Value::as_str),
                item.and_then(|item| item.get("type"))
                    .and_then(Value::as_str),
                item.and_then(Value::as_object)
                    .map(|item| item.keys().cloned().collect::<Vec<_>>()),
            )
        });
        match inbound {
            AiCodexAppServerInbound::ReasoningLifecycle { completed: true } => {
                reasoning_completions += 1;
            }
            AiCodexAppServerInbound::DynamicToolLifecycle {
                completed: true, ..
            } => dynamic_completions += 1,
            AiCodexAppServerInbound::WebSearchLifecycle {
                completed: true, ..
            } => web_search_completions += 1,
            AiCodexAppServerInbound::DynamicToolCall {
                request_id, call, ..
            } => {
                let result = LiveDynamicResponder
                    .respond(call)
                    .await
                    .expect("live responder should bind to the exact canonical call");
                process.send(
                    &actor
                        .dynamic_tool_response(request_id, &result)
                        .expect("live dynamic response should encode"),
                );
            }
            AiCodexAppServerInbound::Notification { method, params } => {
                if method == "item/completed" {
                    match params.pointer("/item/type").and_then(Value::as_str) {
                        Some("agentMessage") => agent_message_completions += 1,
                        Some("sleep") => sleep_completions += 1,
                        _ => {}
                    }
                }
                if method == "turn/completed" {
                    turn_status = params
                        .pointer("/turn/status")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    break;
                }
            }
            _ => {}
        }
    }
    if scenario == "read_state" {
        // Some peers publish the marker immediately after turn/completed.
        for _ in 0..32 {
            if actor.ignored_notification_count() > 0 {
                break;
            }
            let frame = process.receive();
            actor
                .accept(&frame)
                .expect("post-turn frames must remain admitted");
        }
        assert!(
            actor.ignored_notification_count() > 0,
            "peer emitted no read marker"
        );
    }
    assert_eq!(turn_status.as_deref(), Some("completed"));
    assert!(agent_message_completions > 0, "no agent message completed");
    match scenario.as_str() {
        "reasoning" | "read_state" => assert!(
            reasoning_completions > 0,
            "prompt emitted no reasoning, so this run proves nothing"
        ),
        "dynamic" => assert_eq!(dynamic_completions, 1),
        "web_search" => assert!(web_search_completions > 0, "no web search completed"),
        _ => assert!(sleep_completions > 0, "no sleep item completed"),
    }
    if std::env::var_os("GRAPHQL_ORM_AI_CODEX_LIVE_CLEANUP").is_some() {
        drop(process);
        live_cleanup_converges(&executable, &configured_home, &thread_id);
    }
}

fn live_cleanup_peer(
    executable: &str,
    home: &std::path::Path,
) -> (LiveCodexProcess, AiCodexAppServerProtocolActor) {
    let mut process = LiveCodexProcess::launch(executable, home.to_path_buf());
    let mut actor = AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).unwrap();
    process.send(
        &actor
            .initialize_with_dynamic_tools("graphql_orm_ai_cleanup", "Cleanup test", "1.0.0")
            .unwrap(),
    );
    loop {
        match actor.accept(&process.receive()).unwrap() {
            AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            } => break,
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            other => panic!("unexpected initialization frame: {other:?}"),
        }
    }
    process.send(&actor.initialized().unwrap());
    (process, actor)
}

/// Whether a fresh process's bounded scan proves the thread absent.
fn live_absence_confirmed(
    executable: &str,
    home: &std::path::Path,
    cursor: &crate::AiProviderSessionCursor,
) -> bool {
    let (mut process, mut actor) = live_cleanup_peer(executable, home);
    process.send(&actor.begin_thread_absence_confirmation(cursor).unwrap());
    for _ in 0..MAXIMUM_THREAD_STATE_INDEX_PAGES + 4 {
        let frame = process.receive();
        match actor.accept(&frame) {
            Ok(AiCodexAppServerInbound::ThreadAbsenceScanContinue) => {
                process.send(&actor.continue_thread_absence_confirmation().unwrap());
            }
            Ok(AiCodexAppServerInbound::ThreadAbsenceConfirmed) => return true,
            Ok(AiCodexAppServerInbound::ThreadAbsenceTargetPresent) => return false,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    panic!("absence scan did not converge within its bound");
}

/// Real-peer proof for cleanup that requires absence even after a delete
/// acknowledgement: a thread that really ran a turn must not scan as absent,
/// must scan as absent straight after an acknowledged delete, and a repeated
/// delete must leave that proof intact. Reports only the error's code and class.
fn live_cleanup_converges(executable: &str, home: &std::path::Path, thread_id: &str) {
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", thread_id).unwrap();
    assert!(
        !live_absence_confirmed(executable, home, &cursor),
        "a thread that ran a turn scanned as absent, so the scan proves nothing"
    );
    let (mut process, mut actor) = live_cleanup_peer(executable, home);
    process.send(&actor.delete_thread(&cursor).unwrap());
    loop {
        match actor
            .accept(&process.receive())
            .expect("deleting a thread that exists should be acknowledged")
        {
            AiCodexAppServerInbound::Response {
                method: "thread/delete",
                ..
            } => break,
            _ => continue,
        }
    }
    drop(process);
    assert!(
        live_absence_confirmed(executable, home, &cursor),
        "an acknowledged delete did not scan as absent, so cleanup would never settle"
    );
    let (mut process, mut actor) = live_cleanup_peer(executable, home);
    process.send(&actor.delete_thread(&cursor).unwrap());
    let envelope = loop {
        let envelope: Value = serde_json::from_slice(&process.receive()).unwrap();
        if envelope.get("id").is_some() {
            break envelope;
        }
    };
    let class = envelope
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(|message| {
            message
                .split(|character: char| !character.is_ascii_alphabetic())
                .filter(|word| !word.is_empty())
                .take(6)
                .collect::<Vec<_>>()
                .join(" ")
        });
    eprintln!(
        "repeated delete: code={:?} class={class:?}",
        envelope.pointer("/error/code")
    );
    drop(process);
    assert!(
        live_absence_confirmed(executable, home, &cursor),
        "a repeated delete disturbed the absence proof"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires the reviewed Codex CLI 0.148.0 binary and disposable configured home"]
async fn live_codex_0148_unreachable_url_web_search_uses_strict_actor() {
    let executable = std::env::var("GRAPHQL_ORM_AI_CODEX_0148_BIN")
        .expect("set GRAPHQL_ORM_AI_CODEX_0148_BIN to the reviewed absolute binary path");
    assert!(PathBuf::from(&executable).is_absolute());
    let version = Command::new(&executable)
        .arg("--version")
        .env_clear()
        .output()
        .expect("reviewed Codex version should execute");
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout)
            .expect("version should be UTF-8")
            .trim(),
        "codex-cli 0.148.0"
    );

    let configured_home = PathBuf::from(
        std::env::var_os("GRAPHQL_ORM_AI_CODEX_0148_HOME")
            .expect("set GRAPHQL_ORM_AI_CODEX_0148_HOME to a disposable configured home"),
    );
    let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
        AiCodexAppServerModelToolMode::Direct,
    )
    .expect("direct-tool live profile should validate")
    .with_web_search(true);
    let mut process = LiveCodexProcess::launch_with_profile(&executable, configured_home, profile);
    let mut actor =
        AiCodexAppServerProtocolActor::new(MAXIMUM_FRAME_BYTES).expect("actor should validate");
    process.send(
        &actor
            .initialize_with_dynamic_tools(
                "graphql_orm_ai_live_test",
                "GraphQL ORM AI live test",
                "0.148.0",
            )
            .expect("initialize should encode"),
    );
    loop {
        match actor
            .accept(&process.receive())
            .expect("initialization frame should be strictly admitted")
        {
            AiCodexAppServerInbound::Response {
                method: "initialize",
                ..
            } => break,
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            other => panic!("unexpected initialization frame: {other:?}"),
        }
    }
    process.send(
        &actor
            .initialized()
            .expect("initialized notification should encode"),
    );

    let bootstrap = bootstrap_instructions();
    let mut request = dynamic_model_request();
    request.model = "gpt-5.6-luna".to_owned();
    request.reasoning_effort = ModelReasoningEffort::XHigh;
    request.input = vec![ModelInputBlock::Text {
        text: std::env::var("GRAPHQL_ORM_AI_CODEX_0148_WEB_SEARCH_PROMPT").unwrap_or_else(|_| {
            "Tell me about the public site https://host-that-does-not-exist.invalid/".to_owned()
        }),
    }];
    request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: ModelWebSearchDomainPolicy::PublicWeb,
    }];
    request.maximum_builtin_tool_calls = Some(8);
    request.maximum_output_tokens = Some(512);
    let input = AiCodexAppServerTurnInput::try_from_retained_dynamic_request(request, &bootstrap)
        .expect("retained web-search input should validate");
    process.send(
        &actor
            .start_persistent_empty_thread_with_web_search(
                input.model(),
                input.reasoning_effort(),
                &bootstrap,
                input.tools(),
                input.web_search(),
            )
            .expect("persistent web-search thread should encode"),
    );
    let mut response_thread_id = None;
    let mut notification_thread_id = None;
    for _ in 0..8 {
        match actor
            .accept(&process.receive())
            .expect("thread frame should be admitted")
        {
            AiCodexAppServerInbound::Response {
                method: "thread/start",
                result,
                ..
            } => {
                response_thread_id = Some(
                    nested_reference(&result, "thread", "id")
                        .expect("response thread identity should validate")
                        .to_owned(),
                );
            }
            AiCodexAppServerInbound::Notification { method, params }
                if method == "thread/started" =>
            {
                notification_thread_id = Some(
                    nested_reference(&params, "thread", "id")
                        .expect("notification thread identity should validate")
                        .to_owned(),
                );
            }
            AiCodexAppServerInbound::RemoteControlDisabled => {}
            other => panic!("unexpected thread frame: {other:?}"),
        }
        if response_thread_id.is_some() && notification_thread_id.is_some() {
            break;
        }
    }
    assert_eq!(response_thread_id, notification_thread_id);
    let thread_id = response_thread_id.expect("both thread lifecycle frames should arrive");
    process.send(
        &actor
            .start_turn(&thread_id, &input)
            .expect("web-search turn should encode"),
    );

    let mut completed_searches = 0_u32;
    let mut turn_completed = false;
    for _ in 0..1_024 {
        let frame = process.receive();
        let envelope: Value =
            serde_json::from_slice(&frame).expect("web-search frame should remain valid JSON");
        let inbound = actor.accept(&frame).unwrap_or_else(|error| {
            let item = envelope.pointer("/params/item");
            let item_keys = item
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let action = item.and_then(|item| item.get("action"));
            let action_keys = action
                .and_then(Value::as_object)
                .map(|object| object.keys().cloned().collect::<Vec<_>>());
            let action_url = action.and_then(|action| action.get("url"));
            let action_url_shape = action_url.map(|url| {
                let parsed = url.as_str().and_then(|url| url::Url::parse(url).ok());
                (
                    match url {
                        Value::Null => "null",
                        Value::String(_) => "string",
                        _ => "other",
                    },
                    url.as_str().map(str::len),
                    parsed.as_ref().map(url::Url::scheme).map(str::to_owned),
                )
            });
            let result_shapes = item
                .and_then(|item| item.get("results"))
                .and_then(Value::as_array)
                .map(|results| {
                    results
                        .iter()
                        .map(|result| {
                            (
                                result.get("type").and_then(Value::as_str).map(str::to_owned),
                                result
                                    .as_object()
                                    .map(|object| object.keys().cloned().collect::<Vec<_>>()),
                            )
                        })
                        .collect::<Vec<_>>()
                });
            panic!(
                "web-search frame was rejected: {error:?}; method={:?}; item_type={:?}; item_keys={item_keys:?}; action_type={:?}; action_keys={action_keys:?}; action_url_shape={action_url_shape:?}; query_bytes={:?}; result_shapes={result_shapes:?}; started_searches={}; maximum_searches={:?}",
                envelope.get("method").and_then(Value::as_str),
                item.and_then(|item| item.get("type")).and_then(Value::as_str),
                action.and_then(|action| action.get("type")).and_then(Value::as_str),
                item.and_then(|item| item.get("query")).and_then(Value::as_str).map(str::len),
                actor.started_web_search_calls,
                actor.active_web_search_maximum_calls,
            );
        });
        match inbound {
            AiCodexAppServerInbound::WebSearchLifecycle {
                completed: true, ..
            } => completed_searches += 1,
            AiCodexAppServerInbound::Notification { ref method, .. }
                if method == "turn/completed" =>
            {
                turn_completed = true;
                break;
            }
            AiCodexAppServerInbound::Response { .. }
            | AiCodexAppServerInbound::Notification { .. }
            | AiCodexAppServerInbound::WebSearchLifecycle { .. }
            | AiCodexAppServerInbound::ReasoningLifecycle { .. }
            | AiCodexAppServerInbound::RuntimeWarning => {}
            other => panic!("unexpected web-search frame: {other:?}"),
        }
    }
    assert!(turn_completed);
    assert!(completed_searches > 0);
}
