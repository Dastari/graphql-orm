//! Refusals through the complete provider path. Every case must end the turn
//! with its exact error, without usage or completion, and stop the process.

use super::*;
use crate::AiNativeToolControlKind;

const SESSION: &str = "sess-refusal";

/// Answers the handshake, then plays the frames built for the advertised
/// broker channel once the prompt arrives.
struct TurnTransport<F> {
    session_new: Vec<u8>,
    after_prompt: SyncMutex<Option<F>>,
    inbound: Mutex<VecDeque<Vec<u8>>>,
    channel: SyncMutex<String>,
    written: SyncMutex<Vec<Value>>,
}

#[async_trait]
impl<F> AcpWireTransport for TurnTransport<F>
where
    F: FnOnce(&str) -> Vec<Value> + Send,
{
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let value = parse_strict_json_slice(&frame)?;
        self.written.lock().unwrap().push(value.clone());
        let frames = match value["method"].as_str() {
            Some("initialize") => vec![synthetic_golden_init_response(1)],
            Some("authenticate") => vec![synthetic_golden_auth_response(2)],
            Some("session/new") => {
                *self.channel.lock().unwrap() = value["params"]["brokerChannel"]["channelId"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                vec![self.session_new.clone()]
            }
            Some("session/prompt") => {
                let build = self.after_prompt.lock().unwrap().take().unwrap();
                let channel = self.channel.lock().unwrap().clone();
                build(&channel).into_iter().map(json_line).collect()
            }
            _ => Vec::new(),
        };
        self.inbound.lock().await.extend(frames);
        Ok(())
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.inbound
            .lock()
            .await
            .pop_front()
            .ok_or(ProviderError::Unavailable)
    }
}

struct Turn {
    dispatched: bool,
    events: Vec<ProviderEvent>,
    error: Option<ProviderError>,
    written: Vec<Value>,
    killed: bool,
}

impl Turn {
    #[track_caller]
    fn refused(&self, label: &str, expected: Failure) {
        assert!(
            matches!(&self.error, Some(ProviderError::Classified(actual)) if *actual == expected),
            "{label}: expected {expected:?}, got {:?}",
            self.error
        );
        self.ended_without_completion(label);
    }

    #[track_caller]
    fn ended_without_completion(&self, label: &str) {
        assert!(self.killed, "{label}: the process must be stopped");
        assert!(
            !self.events.iter().any(|event| matches!(
                event,
                ProviderEvent::Usage { .. } | ProviderEvent::ResponseCompleted { .. }
            )),
            "{label}: a refused turn must not complete"
        );
    }

    /// Replies to requests from the child. Its own requests carry a method.
    fn replies(&self) -> Vec<&Value> {
        self.written
            .iter()
            .filter(|frame| frame.get("method").is_none())
            .collect()
    }
}

async fn run_turn(
    session_new: Vec<u8>,
    responder: Arc<FakeDynamicResponder>,
    after_prompt: impl FnOnce(&str) -> Vec<Value> + Send + 'static,
) -> Turn {
    // One lease per user and process: parallel tests each need their own user.
    static TURNS: AtomicUsize = AtomicUsize::new(0);
    let turn = TURNS.fetch_add(1, Ordering::Relaxed);
    let (_lock_dir, registration) = synthetic_registration(&format!("agy_refusals_{turn}"));
    let registration = Arc::new(registration);
    let transport = Arc::new(TurnTransport {
        session_new,
        after_prompt: SyncMutex::new(Some(after_prompt)),
        inbound: Mutex::new(VecDeque::new()),
        channel: SyncMutex::new(String::new()),
        written: SyncMutex::new(Vec::new()),
    });
    let kill = Arc::new(SpyKillHandle::new());
    let grants = Arc::new(AiAntigravityInteractiveGrantService::new());
    let provider = AiAntigravityAcpProvider::with_launcher(
        registration.clone(),
        grants.clone(),
        Arc::new(SyntheticLauncher {
            manifest: synthetic_manifest(SYNTHETIC_SHA),
            transport: transport.clone(),
            kill: kill.clone(),
            launches: AtomicUsize::new(0),
        }),
        Duration::from_secs(5),
    )
    .unwrap();
    let request = synthetic_request("discover");
    let principal = synthetic_principal("human-owner");
    let binding = synthetic_binding_for(&principal);
    let ui = AiAntigravityUiSessionHandle::new();
    grants
        .issue_grant(synthetic_grant(
            &principal,
            synthetic_scope(),
            binding,
            provider.adapter_id(),
            registration.canonical_input_digest(&request).unwrap(),
            &ui,
            Duration::from_secs(30),
        ))
        .unwrap();

    let mut turn = Turn {
        dispatched: false,
        events: Vec::new(),
        error: None,
        written: Vec::new(),
        killed: false,
    };
    match provider
        .dispatch_with_dynamic_tools(
            crate::ModelDispatchRequest::withholding(request.clone()),
            synthetic_context(&request, binding),
            responder,
        )
        .await
    {
        AiProviderDispatchOutcome::Dispatched(mut stream) => {
            turn.dispatched = true;
            while let Some(item) = stream.next().await {
                match item {
                    Ok(event) => turn.events.push(event),
                    Err(error) => {
                        turn.error = Some(error);
                        break;
                    }
                }
            }
            // Read while the stream is alive, so its drop guard proves nothing.
            turn.killed = kill.is_killed();
        }
        AiProviderDispatchOutcome::RejectedBeforeDispatch(error) => {
            turn.killed = kill.is_killed();
            turn.error = Some(error);
        }
        AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => {
            panic!("prompt write must succeed: {error:?}")
        }
    }
    turn.written = transport.written.lock().unwrap().clone();
    turn
}

/// Plays `frame` after the prompt, followed by a clean completion that an
/// ignored refusal would reach.
async fn run_frame(frame: Value) -> (Turn, Arc<FakeDynamicResponder>) {
    let responder = Arc::new(FakeDynamicResponder::new());
    let turn = run_turn(
        synthetic_golden_session_new_response(3, SESSION),
        responder.clone(),
        move |_| vec![frame, end_turn()],
    )
    .await;
    (turn, responder)
}

fn end_turn() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 4,
        "result": { "stopReason": "end_turn", "_meta": { "usage": synthetic_golden_usage(50, 20, 1) } }
    })
}

fn update(update: Value) -> Value {
    json!({
        "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": SESSION, "update": update }
    })
}

fn broker_call(channel: &str, arguments: Value) -> Vec<Value> {
    let frame = |id: u64, message: Value| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "mcp/broker_call",
            "params": { "channelId": channel, "message": message }
        })
    };
    vec![
        frame(
            100,
            json!({
                "jsonrpc": "2.0", "id": "init-1", "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }),
        ),
        frame(
            101,
            json!({
                "jsonrpc": "2.0", "id": "tc-1", "method": "tools/call",
                "params": { "name": "graphql_capabilities_discover", "arguments": arguments }
            }),
        ),
        end_turn(),
    ]
}

async fn run_broker_call(output: Value, arguments: Value) -> (Turn, Arc<FakeDynamicResponder>) {
    let responder = Arc::new(FakeDynamicResponder::replying(output));
    let turn = run_turn(
        synthetic_golden_session_new_response(3, SESSION),
        responder.clone(),
        move |channel| broker_call(channel, arguments),
    )
    .await;
    (turn, responder)
}

#[tokio::test]
async fn runtime_control_replies_stop_the_turn_before_delivery() {
    let mut replies = vec![
        AiNativeToolControlKind::ApprovalPending.model_value(),
        AiNativeToolControlKind::ConsequentialCallsPaused.model_value(),
    ];
    // Unknown, malformed and absent control kinds stay refused.
    for status in [json!("FutureControl"), json!(7), Value::Null] {
        let mut unknown = AiNativeToolControlKind::ApprovalPending.model_value();
        unknown["status"] = status;
        replies.push(unknown);
    }
    let mut missing = AiNativeToolControlKind::ApprovalPending.model_value();
    missing.as_object_mut().unwrap().remove("status");
    replies.push(missing);
    // The older format without guidance fields.
    let mut legacy = AiNativeToolControlKind::ApprovalPending.model_value();
    legacy["formatVersion"] = json!(1);
    legacy
        .as_object_mut()
        .unwrap()
        .retain(|key, _| !matches!(key.as_str(), "requiredNextAction" | "instructions"));
    replies.push(legacy);

    let valid = json!({ "text": "orders", "maximumResults": 3 });
    let invalid = json!({ "text": 7 });
    for reply in replies {
        for (arguments, rejected) in [(valid.clone(), false), (invalid.clone(), true)] {
            let label = format!("{} rejected={rejected}", reply["status"]);
            let (turn, responder) = run_broker_call(reply.clone(), arguments).await;
            assert!(
                matches!(turn.error, Some(ProviderError::Unsupported)),
                "{label}: {:?}",
                turn.error
            );
            turn.ended_without_completion(&label);
            assert_eq!(
                responder.calls.lock().unwrap().len(),
                usize::from(!rejected)
            );
            assert_eq!(
                responder.invalid_calls.lock().unwrap().len(),
                usize::from(rejected)
            );
            assert_eq!(responder.deliveries.load(Ordering::Acquire), 0, "{label}");
            // Only the broker `initialize` was answered.
            assert_eq!(turn.replies().len(), 1, "{label}");
            assert!(
                !turn
                    .events
                    .iter()
                    .any(|event| matches!(event, ProviderEvent::ToolCallCompleted { .. })),
                "{label}"
            );
        }
    }
}

#[tokio::test]
async fn application_results_that_mention_approval_are_delivered() {
    for output in [
        json!({ "status": "approval_required", "approvalRequired": true }),
        json!({ "status": "ApprovalPending" }),
        json!({ "kind": "Invoice", "status": "ConsequentialCallsPaused" }),
        json!({ "rows": [AiNativeToolControlKind::ApprovalPending.model_value()] }),
        // The shape of a GraphQL result whose data looks like a control reply.
        json!({
            "data": AiNativeToolControlKind::ApprovalPending.model_value(),
            "errorCodes": [],
        }),
    ] {
        let (turn, responder) = run_broker_call(
            output.clone(),
            json!({ "text": "orders", "maximumResults": 3 }),
        )
        .await;
        assert!(turn.error.is_none(), "{output}: {:?}", turn.error);
        assert!(matches!(
            turn.events.last(),
            Some(ProviderEvent::ResponseCompleted { .. })
        ));
        assert_eq!(responder.deliveries.load(Ordering::Acquire), 1);
        let replies = turn.replies();
        let text = replies[1]["result"]["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), output);
    }
}

#[tokio::test]
async fn sampling_file_and_terminal_messages_are_refused() {
    for (method, category) in [
        ("session/request_permission", Failure::ProtocolNativeTool),
        ("sampling/createMessage", Failure::ProtocolNativeTool),
        ("fs/read_text_file", Failure::ProtocolNativeTool),
        ("fs/write_text_file", Failure::ProtocolNativeTool),
        ("terminal/create", Failure::ProtocolNativeTool),
        ("terminal/output", Failure::ProtocolNativeTool),
        // Any other request is refused without being recognized.
        ("terminal/wait_for_exit", Failure::ProtocolViolation),
        ("terminal/kill", Failure::ProtocolViolation),
        ("terminal/release", Failure::ProtocolViolation),
        ("elicitation/create", Failure::ProtocolViolation),
        ("tasks/create", Failure::ProtocolViolation),
        ("session/compact", Failure::ProtocolViolation),
        ("display/hint", Failure::ProtocolViolation),
    ] {
        let params = json!({ "sessionId": SESSION });
        let request = json!({ "jsonrpc": "2.0", "id": 99, "method": method, "params": params });
        let mut null_id = request.clone();
        null_id["id"] = Value::Null;
        for (label, frame, category) in [
            ("request", request, category),
            ("null id", null_id, Failure::ProtocolViolation),
        ] {
            let label = format!("{method} {label}");
            let (turn, responder) = run_frame(frame).await;
            turn.refused(&label, category);
            assert!(turn.replies().is_empty(), "{label}: never answered");
            assert!(responder.calls.lock().unwrap().is_empty(), "{label}");
        }
        // The informational rule must not admit the same name without an ID.
        if method != "display/hint" {
            let (turn, _) =
                run_frame(json!({ "jsonrpc": "2.0", "method": method, "params": params })).await;
            turn.refused(
                &format!("{method} notification"),
                Failure::ProtocolUnknownNotification,
            );
        }
    }
}

#[tokio::test]
async fn background_and_compaction_updates_are_refused() {
    for (kind, category) in [
        ("background_task", Failure::ProtocolBackgroundActivity),
        ("subagent_started", Failure::ProtocolBackgroundActivity),
        ("compaction_started", Failure::ProtocolSideInference),
        ("compaction_completed", Failure::ProtocolSideInference),
        // Unreviewed names for the same activity.
        ("background_tasks", Failure::ProtocolUnknownNotification),
        ("subagent_finished", Failure::ProtocolUnknownNotification),
        ("compaction", Failure::ProtocolUnknownNotification),
        ("context_compacted", Failure::ProtocolUnknownNotification),
    ] {
        let (turn, _) = run_frame(update(json!({ "sessionUpdate": kind }))).await;
        turn.refused(kind, category);
        let method = format!("session/{kind}");
        let (turn, _) = run_frame(json!({
            "jsonrpc": "2.0", "method": method, "params": { "sessionId": SESSION }
        }))
        .await;
        turn.refused(&method, Failure::ProtocolUnknownNotification);
    }
}

#[tokio::test]
async fn model_and_configuration_drift_are_refused() {
    const MODEL: &str = "gemini-2.5-pro";
    let with = |fields: Value| {
        let mut change = json!({ "model": MODEL });
        change
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        change
    };
    for kind in ["model_changed", "config_option_update"] {
        let report = |mut change: Value| {
            change["sessionUpdate"] = json!(kind);
            update(change)
        };
        // Confirming the pinned model is not drift.
        let (turn, _) = run_frame(report(with(json!({})))).await;
        assert!(turn.error.is_none(), "{kind}: {:?}", turn.error);

        for change in [
            json!({}),
            json!({ "model": "gemini-other" }),
            json!({ "model": null }),
            json!({ "model": 1 }),
            json!({ "model": [MODEL] }),
            json!({ "model": { "id": MODEL } }),
        ] {
            let label = format!("{kind} {change}");
            let (turn, _) = run_frame(report(change)).await;
            turn.refused(&label, Failure::ProtocolModelMismatch);
        }

        // Naming the expected model must not hide another change, whether or
        // not its name is a known word.
        for extra in [
            json!({ "isolation": "none" }),
            json!({ "isolationMode": "full_access" }),
            json!({ "permissionMode": "auto" }),
            json!({ "autonomy": "full" }),
            json!({ "confirmations": "off" }),
            json!({ "readOnly": false }),
            json!({ "safe": false }),
            json!({ "profile": "unrestricted" }),
            json!({ "webSearch": true }),
            json!({ "browser": true }),
            json!({ "features": ["browser"] }),
            json!({ "workspaceRoot": "/" }),
            json!({ "currentValue": "gemini-other" }),
            json!({ "provider": "vertex" }),
            json!({ "system": "x", "persona": "x" }),
            json!({ "variant": "x", "temperature": 1 }),
            json!({ "name": "isolation", "value": "none" }),
            json!({ "option": "autonomy", "value": "full" }),
            json!({ "configOptions": [{ "id": "mode" }] }),
            json!({ "displayLabel": "Pro" }),
            json!({ "zzUnknown": null }),
            json!({ "_meta": {} }),
        ] {
            let label = format!("{kind} {extra}");
            let (turn, _) = run_frame(report(with(extra))).await;
            turn.refused(&label, Failure::ProtocolViolation);
        }

        // The envelope and its parameters are as closed as the update.
        let confirmed = report(with(json!({})));
        let mut parameter = confirmed.clone();
        parameter["params"]["isolation"] = json!("none");
        let mut top = confirmed.clone();
        top["zzUnknown"] = json!(true);
        let mut version = confirmed;
        version["jsonrpc"] = json!(2.0);
        for (label, frame) in [
            ("parameter", parameter),
            ("envelope", top),
            ("version", version),
        ] {
            let (turn, _) = run_frame(frame).await;
            turn.refused(&format!("{kind} {label}"), Failure::ProtocolViolation);
        }
    }

    let mut usage = synthetic_golden_usage(50, 20, 1);
    usage["model"] = json!("gemini-other");
    let (turn, _) = run_frame(update(
        json!({ "sessionUpdate": "usage_update", "usage": usage }),
    ))
    .await;
    turn.refused("usage model", Failure::UsageInvalid);
}

#[tokio::test]
async fn session_mismatches_are_refused() {
    let text = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "wrong session" }
    });
    for (label, params) in [
        (
            "other",
            json!({ "sessionId": "sess-other", "update": text }),
        ),
        ("missing", json!({ "update": text })),
        ("number", json!({ "sessionId": 7, "update": text })),
        ("null", json!({ "sessionId": null, "update": text })),
    ] {
        let (turn, _) = run_frame(json!({
            "jsonrpc": "2.0", "method": "session/update", "params": params
        }))
        .await;
        turn.refused(label, Failure::ProtocolSessionMismatch);
        assert!(
            !turn
                .events
                .iter()
                .any(|event| matches!(event, ProviderEvent::TextDelta { .. })),
            "{label}: text of another session must not reach the host"
        );
    }
    let (turn, _) = run_frame(json!({
        "jsonrpc": "2.0", "method": "display/hint",
        "params": { "sessionId": "sess-other", "displayLabel": "Working" }
    }))
    .await;
    turn.refused("informational", Failure::ProtocolSessionMismatch);
}

#[tokio::test]
async fn handshake_drift_and_requests_stop_the_process_before_the_prompt() {
    let mut other_model = json!({
        "sessionId": SESSION, "model": "gemini-other",
        "isolationMode": "broker_only", "nativeToolsDisabled": true
    });
    let response =
        |result: &Value| json_line(json!({ "jsonrpc": "2.0", "id": 3, "result": result }));
    let model = response(&other_model);
    other_model["model"] = json!("gemini-2.5-pro");
    other_model["sessionId"] = Value::Null;
    let mut cases = vec![
        ("model", model, Failure::ProtocolModelMismatch),
        (
            "session",
            response(&other_model),
            Failure::ProtocolViolation,
        ),
        (
            "early update",
            json_line(update(json!({ "sessionUpdate": "display_banner" }))),
            Failure::ProtocolSessionMismatch,
        ),
    ];
    for method in [
        "session/request_permission",
        "sampling/createMessage",
        "fs/read_text_file",
        "terminal/create",
    ] {
        cases.push((
            method,
            json_line(json!({ "jsonrpc": "2.0", "id": 99, "method": method, "params": {} })),
            Failure::ProtocolViolation,
        ));
    }
    for (label, frame, category) in cases {
        let turn = run_turn(frame, Arc::new(FakeDynamicResponder::new()), |_| {
            unreachable!("no prompt after a refused handshake")
        })
        .await;
        assert!(!turn.dispatched, "{label}");
        turn.refused(label, category);
        assert!(
            !turn
                .written
                .iter()
                .any(|frame| frame["method"] == "session/prompt"),
            "{label}: prompt disclosed"
        );
        assert!(turn.replies().is_empty(), "{label}: never answered");
    }
}
