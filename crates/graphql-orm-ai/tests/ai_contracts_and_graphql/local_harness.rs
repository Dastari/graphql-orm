//! Local harness process, output, and failure contracts.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::TryStreamExt;
use graphql_orm_ai::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiJsonLinesLocalHarnessDriver, AiLocalHarnessLimits, AiLocalHarnessProcess,
    AiLocalHarnessProcessError, AiLocalHarnessProcessLauncher, AiLocalHarnessProcessOutput,
    AiLocalHarnessProvider, AiLocalHarnessRegistration, AiLocalHarnessRegistry, AiProvider,
    AiRunId, AiScope, AiSessionId, AiSourceTrust, DataClassification, ModelContinuation,
    ModelContinuationMode, ModelConversationMessage, ModelConversationToolCall, ModelInputBlock,
    ModelRequest, ModelToolDefinition, ProviderAdapterId, ProviderCapabilities, ProviderError,
    ProviderEvent, ProviderKind, ProviderRequestContext,
};

#[derive(Default)]
struct FakeState {
    launches: usize,
    input: Vec<u8>,
    stdin_closed: bool,
    terminated: bool,
    dropped_before_exit: bool,
    executable: String,
    arguments: Vec<String>,
    sandbox_profile: String,
}

struct FakeLauncher {
    outputs: Mutex<Option<VecDeque<AiLocalHarnessProcessOutput>>>,
    state: Arc<Mutex<FakeState>>,
}

impl FakeLauncher {
    fn new(outputs: Vec<AiLocalHarnessProcessOutput>) -> (Arc<Self>, Arc<Mutex<FakeState>>) {
        let state = Arc::new(Mutex::new(FakeState::default()));
        (
            Arc::new(Self {
                outputs: Mutex::new(Some(outputs.into())),
                state: state.clone(),
            }),
            state,
        )
    }
}

#[async_trait]
impl AiLocalHarnessProcessLauncher for FakeLauncher {
    async fn launch(
        &self,
        registration: Arc<AiLocalHarnessRegistration>,
    ) -> Result<Box<dyn AiLocalHarnessProcess>, AiLocalHarnessProcessError> {
        let mut state = self.state.lock().expect("fake state should lock");
        state.launches += 1;
        state.executable = registration.executable().to_string_lossy().into_owned();
        state.arguments = registration.arguments().to_vec();
        state.sandbox_profile = registration.sandbox_profile().to_owned();
        drop(state);
        let outputs = self
            .outputs
            .lock()
            .expect("fake outputs should lock")
            .take()
            .ok_or(AiLocalHarnessProcessError::Unavailable)?;
        Ok(Box::new(FakeProcess {
            outputs,
            state: self.state.clone(),
            exited: false,
        }))
    }
}

struct FakeProcess {
    outputs: VecDeque<AiLocalHarnessProcessOutput>,
    state: Arc<Mutex<FakeState>>,
    exited: bool,
}

impl Drop for FakeProcess {
    fn drop(&mut self) {
        if !self.exited {
            self.state
                .lock()
                .expect("fake state should lock")
                .dropped_before_exit = true;
        }
    }
}

#[async_trait]
impl AiLocalHarnessProcess for FakeProcess {
    async fn write_stdin(&mut self, bytes: &[u8]) -> Result<(), AiLocalHarnessProcessError> {
        self.state
            .lock()
            .expect("fake state should lock")
            .input
            .extend_from_slice(bytes);
        Ok(())
    }

    async fn close_stdin(&mut self) -> Result<(), AiLocalHarnessProcessError> {
        self.state
            .lock()
            .expect("fake state should lock")
            .stdin_closed = true;
        Ok(())
    }

    async fn next_output(
        &mut self,
    ) -> Result<AiLocalHarnessProcessOutput, AiLocalHarnessProcessError> {
        let output = self
            .outputs
            .pop_front()
            .ok_or(AiLocalHarnessProcessError::OutputFailed)?;
        if matches!(output, AiLocalHarnessProcessOutput::Exited { .. }) {
            self.exited = true;
        }
        Ok(output)
    }

    async fn terminate(&mut self) -> Result<(), AiLocalHarnessProcessError> {
        self.state
            .lock()
            .expect("fake state should lock")
            .terminated = true;
        self.exited = true;
        Ok(())
    }
}

fn capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        streaming: true,
        structured_output: true,
        visible_reasoning_summaries: false,
        custom_tools: true,
        parallel_tool_calls: true,
        stateless_continuation: true,
        local: true,
        maximum_context_tokens: Some(4_096),
        maximum_output_tokens: Some(128),
        ..ProviderCapabilities::default()
    }
}

fn stateless_tool_request(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
            output: serde_json::json!({"records": [54]}),
        }],
        continuation: Some(ModelContinuation::StatelessConversation {
            instructions: vec!["Use only offered tools.".to_owned()],
            messages: vec![
                ModelConversationMessage::User {
                    content: vec![ModelInputBlock::Text {
                        text: "Find record 54".to_owned(),
                    }],
                },
                ModelConversationMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![ModelConversationToolCall {
                        call_id: "call-1".to_owned(),
                        tool_id: "records.read".to_owned(),
                        provider_name: "records_read".to_owned(),
                        tool_fingerprint: "records-read-v1".to_owned(),
                        arguments: serde_json::json!({"id": 54}),
                    }],
                },
            ],
        }),
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: vec![ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "records-read-v1".to_owned(),
            description: "Read one authorized record".to_owned(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }),
            strict: true,
            defer_loading: false,
        }],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: graphql_orm_ai::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: graphql_orm_ai::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    }
}

fn registration(model: &str) -> AiLocalHarnessRegistration {
    AiLocalHarnessRegistration::new(
        model,
        "/opt/reviewed/bin/synthetic-harness",
        vec!["--json-lines".to_owned(), "--single-turn".to_owned()],
        "/var/empty/graphql-orm-ai-harness",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "synthetic-1.0.0",
        "isolated-no-network-v1",
        AiLocalHarnessLimits::default(),
        capabilities(),
    )
    .expect("synthetic registration should validate")
}

fn request(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        instructions: vec!["Return only a short answer.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic local request".to_owned(),
        }],
        continuation: None,
        continuation_mode: graphql_orm_ai::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: graphql_orm_ai::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: graphql_orm_ai::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    }
}

fn context(model_request: &ModelRequest) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let manifest = AiEgressManifest {
        provider_profile_id: "installed-local-profile".to_owned(),
        provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
        model: model_request.model.clone(),
        destination: "installed-local-harness".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope::new("project", "synthetic"),
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: vec![AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic-message".to_owned(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: 1_000_000,
        estimated_tokens: 1_000,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: Some("local".to_owned()),
        policy_version: "test-v1".to_owned(),
        consent_reference: None,
    };
    let proof = AiEgressDecision::allow(&manifest, "test", "test-principal")
        .authorize(&manifest)
        .expect("manifest should authorize");
    let budget = AiBudgetReservation::new_reserved(
        AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        1,
        ProviderKind::LocalHarness,
        &model_request.model,
        "test-pricing-v1",
        AiBudgetAmounts {
            input_tokens: 1_000,
            output_tokens: 1_000,
            runs: 1,
            ..AiBudgetAmounts::default()
        },
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    )
    .expect("budget should validate")
    .authorize_provider_call(
        run_id,
        attempt_id,
        1,
        &ProviderKind::LocalHarness,
        &model_request.model,
        64,
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    let mut context =
        ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
            .expect("context should validate");
    let historical_tool_results = model_request
        .continuation
        .as_ref()
        .into_iter()
        .flat_map(|continuation| match continuation {
            ModelContinuation::StatelessConversation { messages, .. } => messages.as_slice(),
            ModelContinuation::ProviderResponse { .. } => &[],
        })
        .filter(|message| matches!(message, ModelConversationMessage::Tool { .. }))
        .count();
    let current_tool_results = model_request
        .input
        .iter()
        .filter(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
        .count();
    for index in 0..historical_tool_results + current_tool_results {
        let manifest = AiEgressManifest {
            provider_profile_id: "installed-local-profile".to_owned(),
            provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
            model: model_request.model.clone(),
            destination: "installed-local-harness".to_owned(),
            destination_trust: AiDestinationTrust::Local,
            capability: AiEgressCapability::ToolResult,
            scope: AiScope::new("project", "synthetic"),
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: uuid::Uuid::new_v4().to_string(),
                classification: DataClassification::Internal,
                trust: AiSourceTrust::ResolverResult,
            }],
            estimated_bytes: 1_000_000,
            estimated_tokens: 1_000,
            attachment_count: 0,
            purpose: format!("test-tool-result-{index}"),
            retention: "none".to_owned(),
            residency: Some("local".to_owned()),
            policy_version: "test-v1".to_owned(),
            consent_reference: None,
        };
        let proof = AiEgressDecision::allow(&manifest, "test", "test-principal")
            .authorize(&manifest)
            .expect("tool manifest should authorize");
        context = context
            .with_authorized_transfer(manifest, proof)
            .expect("tool transfer should bind");
    }
    context
}

fn encoded_events(events: &[ProviderEvent]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for event in events {
        bytes.extend(serde_json::to_vec(event).expect("event should encode"));
        bytes.push(b'\n');
    }
    bytes
}

#[test]
fn deployment_registration_is_fixed_redacted_and_capability_narrow() {
    let registration = registration("local/synthetic");
    let debug = format!("{registration:?}");
    assert!(!debug.contains("/opt/reviewed"));
    assert!(!debug.contains("--json-lines"));
    assert!(!debug.contains(registration.executable_sha256()));
    assert!(!debug.contains("isolated-no-network-v1"));
    assert!(!debug.contains("synthetic-1.0.0"));

    assert!(matches!(
        AiLocalHarnessRegistration::new(
            "local/synthetic",
            "relative/harness",
            vec![],
            "/var/empty",
            registration.executable_sha256(),
            "1.0.0",
            "sandbox",
            AiLocalHarnessLimits::default(),
            capabilities(),
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));

    let mut unsafe_capabilities = capabilities();
    unsafe_capabilities.code_execution = true;
    assert!(matches!(
        AiLocalHarnessRegistration::new(
            "local/synthetic",
            "/opt/harness",
            vec![],
            "/var/empty",
            registration.executable_sha256(),
            "1.0.0",
            "sandbox",
            AiLocalHarnessLimits::default(),
            unsafe_capabilities,
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn registration_validates_characters_in_paths_arguments_and_version() {
    let valid = registration("local/synthetic");
    let executable = "/opt/café/工具";
    let working_directory = "/var/café/作業";
    let argument = "--label=café-工具";
    let version = "1.0-café";
    let register = |executable: &str, working_directory: &str, argument: &str, version: &str| {
        AiLocalHarnessRegistration::new(
            "local/synthetic",
            executable,
            vec![argument.to_owned()],
            working_directory,
            valid.executable_sha256(),
            version,
            "sandbox",
            AiLocalHarnessLimits::default(),
            capabilities(),
        )
    };

    register(executable, working_directory, argument, version)
        .expect("ordinary non-ASCII paths and text are accepted");

    for ch in [
        '\u{2028}', '\u{2029}', '\r', '\n', '\t', '\x1b', '\0', '\x7f', '\u{0085}', '\u{00AD}',
        '\u{061C}', '\u{200B}', '\u{200F}', '\u{202E}', '\u{2066}', '\u{FEFF}',
    ] {
        let bad_path = format!("/opt/private{ch}value");
        let bad_text = format!("private{ch}value");
        for (field, result) in [
            (
                "executable",
                register(&bad_path, working_directory, argument, version),
            ),
            (
                "working_directory",
                register(executable, &bad_path, argument, version),
            ),
            (
                "arguments",
                register(executable, working_directory, &bad_text, version),
            ),
            (
                "executable_version",
                register(executable, working_directory, argument, &bad_text),
            ),
        ] {
            assert!(
                matches!(result, Err(ProviderError::InvalidConfiguration(ref message))
                    if message == &format!("invalid local-harness {field}")),
                "{field} must refuse {ch:?} with a field-specific error and omit the value: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn fake_process_receives_only_bounded_protocol_and_normalizes_output() {
    let expected_events = vec![
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::TextDelta {
            text: "synthetic answer".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 5,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
    ];
    let encoded = encoded_events(&expected_events);
    let split = encoded.len() / 2;
    let outputs = vec![
        AiLocalHarnessProcessOutput::Stdout(encoded[..split].to_vec()),
        AiLocalHarnessProcessOutput::Stderr(b"synthetic-secret-diagnostic".to_vec()),
        AiLocalHarnessProcessOutput::Stdout(encoded[split..].to_vec()),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ];
    let (launcher, state) = FakeLauncher::new(outputs);
    let driver = Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher));
    let registry = AiLocalHarnessRegistry::new([registration("local/synthetic")])
        .expect("registry should validate");
    let provider = AiLocalHarnessProvider::new(registry, driver);
    let model_request = request("local/synthetic");
    let events = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("fake process should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("fake process events should normalize");
    assert_eq!(events, expected_events);

    let state = state.lock().expect("fake state should lock");
    assert_eq!(state.launches, 1);
    assert_eq!(state.executable, "/opt/reviewed/bin/synthetic-harness");
    assert_eq!(state.arguments, ["--json-lines", "--single-turn"]);
    assert_eq!(state.sandbox_profile, "isolated-no-network-v1");
    assert!(state.stdin_closed);
    assert!(!state.terminated);
    assert!(!state.dropped_before_exit);
    let request_value: serde_json::Value = serde_json::from_slice(
        state
            .input
            .strip_suffix(b"\n")
            .expect("input must be one framed line"),
    )
    .expect("input frame should be JSON");
    assert_eq!(
        request_value["protocol"],
        "graphql-orm-ai/local-harness-jsonl/v2"
    );
    assert_eq!(request_value["model"], "local/synthetic");
    let input_text = String::from_utf8_lossy(&state.input);
    assert!(!input_text.contains("/opt/reviewed"));
    assert!(!input_text.contains("--json-lines"));
    assert!(!input_text.contains("isolated-no-network"));
    assert!(!input_text.contains("synthetic-secret-diagnostic"));
}

#[tokio::test]
async fn stateless_replay_and_native_tool_events_use_the_reviewed_v2_protocol() {
    let expected_events = vec![
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::ToolCallStarted {
            call_id: "call-2".to_owned(),
            tool_id: "records.read".to_owned(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "call-2".to_owned(),
            delta: "{\"id\":".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "call-2".to_owned(),
            arguments: serde_json::json!({"id": 55}),
        },
        ProviderEvent::Usage {
            input_tokens: 40,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
    ];
    let outputs = vec![
        AiLocalHarnessProcessOutput::Stdout(encoded_events(&expected_events)),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ];
    let (launcher, state) = FakeLauncher::new(outputs);
    let provider = AiLocalHarnessProvider::new(
        AiLocalHarnessRegistry::new([registration("local/synthetic")])
            .expect("registry should validate"),
        Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher)),
    );
    let model_request = stateless_tool_request("local/synthetic");
    let events = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("stateless harness process should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("reviewed tool events should normalize");
    assert_eq!(events, expected_events);

    let state = state.lock().expect("fake state should lock");
    let frame: serde_json::Value = serde_json::from_slice(
        state
            .input
            .strip_suffix(b"\n")
            .expect("input must be one framed line"),
    )
    .expect("input frame should be JSON");
    assert_eq!(frame["protocol"], "graphql-orm-ai/local-harness-jsonl/v2");
    assert_eq!(frame["continuation_mode"], "stateless_replay");
    assert_eq!(frame["tools"][0]["tool_id"], "records.read");
    assert_eq!(frame["continuation"]["type"], "stateless_conversation");
    assert_eq!(frame["input"][0]["type"], "tool_result");
}

#[tokio::test]
async fn unknown_model_and_forbidden_process_events_fail_closed() {
    let forbidden = encoded_events(&[
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::ToolCallStarted {
            call_id: "call-1".to_owned(),
            tool_id: "forbidden".to_owned(),
        },
    ]);
    let outputs = vec![
        AiLocalHarnessProcessOutput::Stdout(forbidden),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ];
    let (launcher, state) = FakeLauncher::new(outputs);
    let driver = Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher));
    let registry = AiLocalHarnessRegistry::new([registration("local/synthetic")])
        .expect("registry should validate");
    let provider = AiLocalHarnessProvider::new(registry, driver);

    let unknown_request = request("local/unknown");
    assert!(matches!(
        provider
            .stream(unknown_request.clone().into(), context(&unknown_request))
            .await,
        Err(ProviderError::Unsupported)
    ));
    assert_eq!(state.lock().expect("fake state should lock").launches, 0);

    let model_request = request("local/synthetic");
    let swapped_context = context(&request("local/swapped-budget-model"));
    assert!(matches!(
        provider
            .stream(model_request.clone().into(), swapped_context)
            .await,
        Err(ProviderError::BudgetDenied)
    ));
    assert_eq!(state.lock().expect("fake state should lock").launches, 0);

    let error = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("fake process should start")
        .try_collect::<Vec<_>>()
        .await
        .expect_err("process-requested tool authority must be rejected");
    assert!(matches!(error, ProviderError::Rejected));
    let state = state.lock().expect("fake state should lock");
    assert!(state.terminated);
    assert!(!state.dropped_before_exit);
}

/// Runs one reviewed answer with `extra` frames before its usage event.
async fn run_with_extra_frames(
    extra: &[u8],
) -> (
    Result<Vec<ProviderEvent>, ProviderError>,
    Arc<Mutex<FakeState>>,
) {
    let mut output = encoded_events(&[ProviderEvent::ResponseStarted { response_id: None }]);
    output.extend_from_slice(extra);
    output.extend(encoded_events(&[
        ProviderEvent::Usage {
            input_tokens: 5,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
    ]));
    let (launcher, state) = FakeLauncher::new(vec![
        AiLocalHarnessProcessOutput::Stdout(output),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ]);
    let provider = AiLocalHarnessProvider::new(
        AiLocalHarnessRegistry::new([registration("local/synthetic")])
            .expect("registry should validate"),
        Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher)),
    );
    let model_request = request("local/synthetic");
    let events = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("fake process should start")
        .try_collect::<Vec<_>>()
        .await;
    (events, state)
}

#[tokio::test]
async fn unknown_informational_events_are_dropped_within_a_limit() {
    let label = b"{\"type\":\"display_label\",\"label\":\"peer-canary\"}\n";
    let (events, _) = run_with_extra_frames(label).await;
    let events = events.expect("a label changes nothing");
    assert_eq!(events.len(), 3, "the host sees only reviewed events");
    assert!(!format!("{events:?}").contains("peer-canary"));
    // An added field of a known event is dropped as well.
    let (events, _) = run_with_extra_frames(
        b"{\"type\":\"text_delta\",\"text\":\"x\",\"displayLabel\":\"peer-canary\"}\n",
    )
    .await;
    assert!(!format!("{:?}", events.expect("a label changes nothing")).contains("peer-canary"));

    let (events, state) = run_with_extra_frames(&label.repeat(257)).await;
    assert!(matches!(events, Err(ProviderError::Rejected)));
    assert!(state.lock().expect("fake state should lock").terminated);
}

#[tokio::test]
async fn model_output_outcomes_and_references_under_unknown_types_are_refused() {
    let mut dropped = Vec::new();
    for frame in [
        // Casing/alias of the known `text_delta`: model output.
        r#"{"type":"TextDelta","text":"peer-canary answer"}"#,
        r#"{"type":"textDelta","text":"peer-canary answer"}"#,
        r#"{"type":"text-delta","text":"peer-canary answer"}"#,
        r#"{"type":"message_delta","delta":"peer-canary answer"}"#,
        r#"{"type":"assistant_message","message":"peer-canary answer"}"#,
        // Outcome, approval and accounting under words outside the lists.
        r#"{"type":"display_label","outcome":"failed"}"#,
        r#"{"type":"display_label","decision":"approved"}"#,
        r#"{"type":"display_label","price":3}"#,
        r#"{"type":"display_label","inputtokens":5}"#,
        // Another conversation.
        r#"{"type":"display_label","conversationId":"other"}"#,
    ] {
        let (events, _) = run_with_extra_frames(format!("{frame}\n").as_bytes()).await;
        if events.is_ok() {
            dropped.push(frame);
        }
    }
    assert!(dropped.is_empty(), "silently dropped: {dropped:#?}");
}

#[tokio::test]
async fn unknown_fields_of_known_events_follow_the_same_rule() {
    let mut dropped = Vec::new();
    for frame in [
        r#"{"type":"text_delta","text":"x","toolCall":{"name":"sh"},"approvalRequired":true,"outcome":"failed","priceUsd":50,"conversationId":"other","id":7}"#,
        r#"{"type":"text_delta","text":"x","toolCall":{"name":"sh"}}"#,
        r#"{"type":"text_delta","text":"x","approvalRequired":true}"#,
        r#"{"type":"text_delta","text":"x","outcome":"failed"}"#,
        r#"{"type":"text_delta","text":"x","priceUsd":50}"#,
        r#"{"type":"text_delta","text":"x","conversationId":"other"}"#,
        r#"{"type":"text_delta","text":"x","id":7}"#,
        r#"{"type":"text_delta","text":"x","id":null}"#,
        r#"{"type":"text_delta","text":"x","stopReason":"timeout"}"#,
    ] {
        let (events, _) = run_with_extra_frames(format!("{frame}\n").as_bytes()).await;
        if events.is_ok() {
            dropped.push(frame);
        }
    }
    assert!(dropped.is_empty(), "silently dropped: {dropped:#?}");

    let labelled =
        br#"{"type":"text_delta","text":"answer","createdAt":1,"displayLabel":"Thinking"}"#;
    let (events, _) = run_with_extra_frames(&[labelled.as_slice(), b"\n"].concat()).await;
    let events = events.expect("informational fields of a known event are dropped");
    assert!(events.contains(&ProviderEvent::TextDelta {
        text: "answer".to_owned()
    }));
}

#[tokio::test]
async fn unknown_events_with_a_possible_effect_terminate_the_process() {
    for frame in [
        r#"{"type":"tool_progress"}"#,
        r#"{"type":"approval_needed"}"#,
        r#"{"type":"command_output"}"#,
        r#"{"type":"turn_interrupted"}"#,
        r#"{"type":"display_label","toolName":"peer-canary"}"#,
        r#"{"type":"display_label","status":"waitingOnApproval"}"#,
        // It expects an answer.
        r#"{"type":"display_label","id":1}"#,
        r#"{"type":"display_label","id":null}"#,
        // A known type with a missing field is malformed, not unknown.
        r#"{"type":"text_delta"}"#,
        r#"{"label":"peer-canary"}"#,
        r#"[]"#,
    ] {
        let (events, state) = run_with_extra_frames(format!("{frame}\n").as_bytes()).await;
        let error = events.expect_err("an unknown effect must not be dropped");
        assert!(matches!(error, ProviderError::Rejected), "{frame}");
        assert!(!format!("{error:?} {error}").contains("peer-canary"));
        assert!(state.lock().expect("fake state should lock").terminated);
    }
}

#[tokio::test]
async fn a_profile_bound_harness_launches_only_for_its_own_profile() {
    let provider = |profile: &str| {
        let (launcher, state) = FakeLauncher::new(vec![
            AiLocalHarnessProcessOutput::Stdout(encoded_events(&[
                ProviderEvent::ResponseStarted { response_id: None },
            ])),
            AiLocalHarnessProcessOutput::Exited { success: true },
        ]);
        let provider = AiLocalHarnessProvider::new(
            AiLocalHarnessRegistry::new([registration("local/synthetic")])
                .expect("registry should validate"),
            Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher)),
        )
        .with_provider_profile(profile)
        .expect("profile should validate");
        (provider, state)
    };
    let model_request = request("local/synthetic");
    let (other, state) = provider("another-local-profile");
    assert_eq!(
        other.adapter_id(),
        ProviderAdapterId::for_profile(ProviderKind::LocalHarness, "another-local-profile")
            .expect("profile should validate")
    );
    assert!(matches!(
        other
            .stream(model_request.clone().into(), context(&model_request))
            .await,
        Err(ProviderError::EgressDenied)
    ));
    assert_eq!(state.lock().expect("fake state should lock").launches, 0);

    let (own, state) = provider("installed-local-profile");
    assert!(
        own.stream(model_request.clone().into(), context(&model_request))
            .await
            .is_ok()
    );
    assert_eq!(state.lock().expect("fake state should lock").launches, 1);
}

#[tokio::test]
async fn output_limits_and_truncated_frames_terminate_the_process() {
    let oversized_stderr = vec![b'x'; AiLocalHarnessLimits::default().maximum_stderr_bytes() + 1];
    let outputs = vec![
        AiLocalHarnessProcessOutput::Stderr(oversized_stderr),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ];
    let (launcher, state) = FakeLauncher::new(outputs);
    let provider = AiLocalHarnessProvider::new(
        AiLocalHarnessRegistry::new([registration("local/synthetic")])
            .expect("registry should validate"),
        Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher)),
    );
    let model_request = request("local/synthetic");
    let error = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("fake process should start")
        .try_collect::<Vec<_>>()
        .await
        .expect_err("oversized stderr must fail");
    assert!(matches!(error, ProviderError::Rejected));
    assert!(state.lock().expect("fake state should lock").terminated);

    let outputs = vec![
        AiLocalHarnessProcessOutput::Stdout(b"{\"type\":\"response_started\"}".to_vec()),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ];
    let (launcher, state) = FakeLauncher::new(outputs);
    let provider = AiLocalHarnessProvider::new(
        AiLocalHarnessRegistry::new([registration("local/synthetic")])
            .expect("registry should validate"),
        Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher)),
    );
    let error = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("fake process should start")
        .try_collect::<Vec<_>>()
        .await
        .expect_err("a partial final frame must fail");
    assert!(matches!(error, ProviderError::Rejected));
    assert!(state.lock().expect("fake state should lock").terminated);
}

#[tokio::test]
async fn dropping_a_partial_stream_invokes_the_launcher_kill_on_drop_contract() {
    let complete_events = encoded_events(&[
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::TextDelta {
            text: "more output would follow".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
    ]);
    let outputs = vec![
        AiLocalHarnessProcessOutput::Stdout(complete_events),
        AiLocalHarnessProcessOutput::Exited { success: true },
    ];
    let (launcher, state) = FakeLauncher::new(outputs);
    let provider = AiLocalHarnessProvider::new(
        AiLocalHarnessRegistry::new([registration("local/synthetic")])
            .expect("registry should validate"),
        Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher)),
    );
    let model_request = request("local/synthetic");
    let mut stream = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("fake process should start");
    assert!(matches!(
        stream.try_next().await.expect("first frame should parse"),
        Some(ProviderEvent::ResponseStarted { response_id: None })
    ));
    drop(stream);
    tokio::task::yield_now().await;
    assert!(
        state
            .lock()
            .expect("fake state should lock")
            .dropped_before_exit
    );
}

#[test]
fn registration_environment_allowlist_is_empty_by_default_and_opts_in_safely() {
    let default_registration = registration("local/synthetic");
    assert!(default_registration.environment_allowlist().is_empty());
    assert!(
        default_registration
            .environment_allowlist()
            .filter_environment([
                ("LANG", "C.UTF-8"),
                ("HOST_SECRET_TOKEN", "synthetic-secret"),
            ])
            .expect("empty allowlist filters cleanly")
            .is_empty()
    );

    let opted_in = default_registration
        .clone()
        .with_environment_allowlist(["LANG", "TZ"])
        .expect("explicit safe allowlist should validate");
    assert_eq!(opted_in.environment_allowlist().len(), 2);
    assert!(opted_in.environment_allowlist().contains("LANG"));
    assert!(opted_in.environment_allowlist().contains("TZ"));
    let filtered = opted_in
        .environment_allowlist()
        .filter_environment([
            ("LANG", "C.UTF-8"),
            ("TZ", "UTC"),
            ("HOST_SECRET_TOKEN", "synthetic-secret"),
        ])
        .expect("filtering should succeed");
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered.get("LANG").map(String::as_str), Some("C.UTF-8"));
    assert_eq!(filtered.get("TZ").map(String::as_str), Some("UTC"));
    assert!(!filtered.contains_key("HOST_SECRET_TOKEN"));

    // Debug output remains redacted and does not reveal allowlisted names.
    let debug = format!("{opted_in:?}");
    assert!(!debug.contains("LANG"));
    assert!(debug.contains("environment_allowlist_count: 2"));

    for bad in [
        "",
        "FOO=BAR",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "BASH_ENV",
        "IFS",
    ] {
        assert!(
            matches!(
                default_registration
                    .clone()
                    .with_environment_allowlist([bad]),
                Err(ProviderError::InvalidConfiguration(_))
            ),
            "with_environment_allowlist must reject {bad:?}"
        );
    }
}
