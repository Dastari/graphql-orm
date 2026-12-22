use super::*;
use crate::{
    AiProvider, AiProviderSessionActivation, AiSupervisedAgentCoordinator,
    AiSupervisedAgentCoordinatorLimits, AiSupervisedAgentRunOutcome, AiSupervisedAgentTurnPlan,
    AiSupervisedAgentTurnPlanner, OrmAiProviderOutputService, ProviderCapabilities,
    ProviderEventStream,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CallbackScenario {
    #[default]
    MixedApproval,
    AdmissionLimited,
    StreamLimited,
    InvalidReadFirst,
    InvalidMutation,
    FixedBroker,
    AutomaticCompleted,
    RefusedAutomaticCompleted,
    MfaPreflightCompleted,
    DeniedPreflightCompleted,
    TamperedPreflight,
    FailedReadCompleted,
    BrokerCompleted,
    BrokeredMutationCompleted,
    ReadOnlyCompleted,
    EmptyCompleted,
    TamperedResult,
    ChangedStepVersion,
    ChangedCohort,
    StaleLease,
}

impl CallbackScenario {
    fn completes(self) -> bool {
        matches!(
            self,
            Self::AutomaticCompleted
                | Self::RefusedAutomaticCompleted
                | Self::MfaPreflightCompleted
                | Self::DeniedPreflightCompleted
                | Self::TamperedPreflight
                | Self::FailedReadCompleted
                | Self::BrokerCompleted
                | Self::BrokeredMutationCompleted
                | Self::ReadOnlyCompleted
                | Self::EmptyCompleted
                | Self::TamperedResult
                | Self::ChangedStepVersion
                | Self::ChangedCohort
                | Self::StaleLease
        )
    }
    fn rejects_completion(self) -> bool {
        matches!(
            self,
            Self::TamperedResult
                | Self::TamperedPreflight
                | Self::ChangedStepVersion
                | Self::ChangedCohort
                | Self::StaleLease
        )
    }
    fn broker(self) -> bool {
        matches!(
            self,
            Self::FixedBroker | Self::BrokerCompleted | Self::BrokeredMutationCompleted
        )
    }
}

#[derive(Default)]
struct MixedRetainedProvider {
    scenario: CallbackScenario,
    turns: AtomicUsize,
    created: AtomicUsize,
    live: std::sync::Mutex<Option<crate::AiProviderRunBinding>>,
    closed: std::sync::Mutex<Vec<crate::AiProviderRunCloseReason>>,
    invalid_mutations_rejected: Arc<AtomicUsize>,
    replies: Arc<Mutex<Vec<serde_json::Value>>>,
    database: std::sync::Mutex<Option<Database<SqliteBackend>>>,
}

#[async_trait]
impl AiProvider for MixedRetainedProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(ProviderKind::OpenAiCompatible)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            custom_tools: true,
            provider_retained_continuation: true,
            capability_delivery_modes: [
                AiCapabilityDeliveryMode::EagerExact,
                AiCapabilityDeliveryMode::FixedBroker,
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        }
    }

    async fn create_empty_session(
        &self,
        binding: &crate::AiProviderRunBinding,
        _: &AiProviderSessionDescriptor,
        _: &ModelRequest,
    ) -> Result<AiProviderSessionCursor, ProviderError> {
        assert_eq!(self.created.fetch_add(1, Ordering::SeqCst), 0);
        if self.scenario == CallbackScenario::AdmissionLimited {
            return Err(ProviderError::RateLimited);
        }
        assert!(self.live.lock().unwrap().replace(*binding).is_none());
        AiProviderSessionCursor::new("test.thread", "coordinator-native-thread")
            .map_err(|_| ProviderError::Rejected)
    }

    async fn close_run(
        &self,
        binding: &crate::AiProviderRunBinding,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<crate::AiProviderRunCloseOutcome, ProviderError> {
        let database = self.database.lock().unwrap().clone().unwrap();
        if reason == crate::AiProviderRunCloseReason::Parked {
            let rows =
                crate::orm_provider_session::AiProviderSessionBindingRecord::query(database.pool())
                    .fetch_all()
                    .await
                    .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].state, "parked_wait",
                "process closes only after durable park"
            );
        } else if reason == crate::AiProviderRunCloseReason::Completed {
            let run = AiRunRecord::find_by_id(&database, &binding.run_id().0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                run.state, "completed",
                "process closes only after durable terminal write"
            );
        }
        let mut live = self.live.lock().unwrap();
        if live.as_ref().is_some_and(|current| current == binding) {
            live.take();
            self.closed.lock().unwrap().push(reason);
            Ok(crate::AiProviderRunCloseOutcome::Closed)
        } else {
            Ok(crate::AiProviderRunCloseOutcome::NotActive)
        }
    }

    async fn stream(
        &self,
        _: crate::ModelDispatchRequest,
        _: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        panic!("mixed coordinator must use the native callback transport")
    }

    async fn stream_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, _) = request.into_parts();
        context.validate_request(self.adapter_id().kind(), &request)?;
        let turn = self.turns.fetch_add(1, Ordering::SeqCst);
        if self.scenario == CallbackScenario::StreamLimited {
            return Err(ProviderError::RateLimited);
        }
        let opened = context.provider_session().ok_or(ProviderError::Rejected)?;
        assert_eq!(opened.cursor().kind(), "test.thread");
        if turn == 0 {
            assert_eq!(
                opened.activation(),
                AiProviderSessionActivation::NewlyBoundEmpty
            );
            assert!(request.continuation.is_none());
        } else {
            assert_eq!(turn, 1, "approval resume must not replay a provider turn");
            assert!(
                self.live
                    .lock()
                    .unwrap()
                    .replace(context.run_binding().unwrap())
                    .is_none(),
                "approved retained resume starts a fresh process after park cleanup"
            );
            assert_eq!(
                *self.closed.lock().unwrap(),
                vec![crate::AiProviderRunCloseReason::Parked]
            );
            assert_eq!(
                opened.activation(),
                AiProviderSessionActivation::ExistingRetained
            );
            assert!(
                matches!(request.input.as_slice(), [ModelInputBlock::Json { value }]
                if value["kind"] == "FrameworkApprovedToolOutcome" && value["state"] == "completed")
            );
            assert!(request.native_approved_outcome_hash().is_some());
        }
        let scenario = self.scenario;
        let invalid_mutations_rejected = self.invalid_mutations_rejected.clone();
        let replies = self.replies.clone();
        let database = self.database.lock().unwrap().clone().unwrap();
        Ok(Box::pin(async_stream::try_stream! {
            let response = format!("native-coordinator-{turn}");
            yield ProviderEvent::ResponseStarted { response_id: Some(response.clone()) };
            if turn == 0 {
                if matches!(scenario, CallbackScenario::InvalidReadFirst | CallbackScenario::InvalidMutation | CallbackScenario::FailedReadCompleted) {
                    let tool_id = if scenario != CallbackScenario::InvalidMutation {
                        "records.read"
                    } else {
                        "records.automatic"
                    };
                    let definition = request.tools.iter().find(|tool| tool.tool_id == tool_id).unwrap();
                    let call_id = "native-coordinator-invalid".to_owned();
                    let arguments = json!({"recordId":false});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:tool_id.to_owned() };
                    let reply = responder.reject_invalid_arguments(
                        crate::ProviderInvalidDynamicToolCall::from_definition(
                            &response, &call_id, definition, arguments.clone(),
                        )?,
                    ).await;
                    if scenario == CallbackScenario::InvalidMutation {
                        assert!(matches!(reply, Err(ProviderError::Rejected)),
                            "a schema-invalid mutation must never become a safe read retry");
                        invalid_mutations_rejected.fetch_add(1, Ordering::SeqCst);
                        Err::<(), _>(ProviderError::Rejected)?;
                    }
                    let reply = reply?;
                    assert_eq!(reply.output(), &crate::AiApplicationToolFailureEnvelope::new(
                        crate::AiApplicationToolFailureCode::InvalidArguments,
                    ).to_json());
                    replies.lock().await.push(reply.output().clone());
                    let calls = AiToolCallRecord::query(database.pool()).fetch_all().await.unwrap();
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0].state, "execution_failed");
                    assert_eq!(calls[0].tool_call_index, 0);
                    assert_eq!(calls[0].authorization_code.as_deref(), Some("invalid_arguments"));
                    assert!(calls[0].protected_result.is_some());
                    assert!(calls[0].completed_at.is_some());
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                }
                if scenario == CallbackScenario::BrokeredMutationCompleted {
                    // Discover, describe and execute a generated mutation
                    // through the fixed broker: the coordinator classifies
                    // the resolved automatic mutation and runs it once.
                    let tool = |id: &str| request.tools.iter().find(|tool| tool.tool_id == id).unwrap();
                    let discover = tool(AI_CAPABILITY_DISCOVER_TOOL_ID);
                    let call_id = "native-mutation-discover".to_owned();
                    let arguments = json!({"text":"create record", "kind":"generated_mutation", "maximumResults":2});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:discover.tool_id.clone() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(&response, &call_id, discover, arguments.clone())?).await?;
                    let candidate = reply.output()["candidates"][0].clone();
                    assert_eq!(candidate["kind"], "generated_mutation", "{:?}", reply.output());
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                    let describe = tool(AI_CAPABILITY_DESCRIBE_TOOL_ID);
                    let call_id = "native-mutation-describe".to_owned();
                    let arguments = json!({"capabilityId":candidate["capabilityId"], "candidateReference":candidate["candidateReference"]});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:describe.tool_id.clone() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(&response, &call_id, describe, arguments.clone())?).await?;
                    assert_eq!(reply.output()["effect"], "automatic", "{:?}", reply.output());
                    let loaded = reply.output()["loadedReference"].clone();
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                    let execute = tool(AI_CAPABILITY_EXECUTE_TOOL_ID);
                    let call_id = "native-mutation-execute".to_owned();
                    let arguments = json!({"loadedReference":loaded,
                        "arguments":[{"name":"input.subject", "value":"through the broker"}],
                        "selections":["recordId", "subject"]});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:execute.tool_id.clone() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(&response, &call_id, execute, arguments.clone())?).await?;
                    assert_eq!(reply.output()["data"]["CreateRecord"]["recordId"], "generated-record-1", "{:?}", reply.output());
                    replies.lock().await.push(reply.output().clone());
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                } else if scenario.broker() {
                    let definition = request.tools.iter().find(|tool| tool.tool_id == AI_CAPABILITY_DISCOVER_TOOL_ID).unwrap();
                    let call_id = "native-broker-discover".to_owned();
                    let arguments = json!({"text":"records", "maximumResults":2});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:definition.tool_id.clone() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(
                        &response, &call_id, definition, arguments.clone(),
                    )?).await?;
                    assert!(reply.output()["candidates"].is_array(), "broker should return bounded discovery metadata: {:?}", reply.output());
                    let candidate = reply.output()["candidates"][0].clone();
                    replies.lock().await.push(reply.output().clone());
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                    let describe = request.tools.iter().find(|tool| tool.tool_id == AI_CAPABILITY_DESCRIBE_TOOL_ID).unwrap();
                    let call_id = "native-broker-describe".to_owned();
                    let arguments = json!({"capabilityId":candidate["capabilityId"], "candidateReference":candidate["candidateReference"]});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:describe.tool_id.clone() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(&response, &call_id, describe, arguments.clone())?).await?;
                    let loaded = reply.output()["loadedReference"].clone();
                    assert!(loaded.is_string());
                    replies.lock().await.push(reply.output().clone());
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                    let execute = request.tools.iter().find(|tool| tool.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID).unwrap();
                    let call_id = "native-broker-execute".to_owned();
                    let arguments = json!({"loadedReference":loaded,
                        "arguments":[{"name":"recordId", "value":"record-42"}],
                        "selections":["recordId", "subject"], "relationshipArguments":[],
                        "relationshipMaximumItems":[], "maximumItems":null});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:execute.tool_id.clone() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(&response, &call_id, execute, arguments.clone())?).await?;
                    assert_eq!(reply.output()["data"]["GeneratedRecord"]["recordId"], "record-42", "broker execute should return exact resolver result: {:?}", reply.output());
                    replies.lock().await.push(reply.output().clone());
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                }
                let callbacks: &[(usize, &str, &str)] = match scenario {
                    CallbackScenario::EmptyCompleted | CallbackScenario::BrokeredMutationCompleted => &[],
                    CallbackScenario::ReadOnlyCompleted => &[(0, "records.read", "ordinary")],
                    CallbackScenario::MfaPreflightCompleted | CallbackScenario::TamperedPreflight => &[(0, "records.automatic", "mfa"), (1, "records.read", "after-mfa-refusal")],
                    CallbackScenario::DeniedPreflightCompleted => &[(0, "records.automatic", "preflight-denied"), (1, "records.read", "after-permission-refusal")],
                    scenario if scenario.completes() => &[(0, "records.automatic", "ordinary"), (1, "records.read", "after-effect")],
                    _ => &[(0, "records.automatic", "ordinary"), (1, "records.automatic", "review"), (2, "records.automatic", "later"), (3, "records.read", "after-pending")],
                };
                for &(index, tool_id, record_id) in callbacks {
                    let definition = request.tools.iter().find(|tool| tool.tool_id == tool_id).unwrap();
                    let call_id = format!("native-coordinator-call-{index}");
                    let arguments = json!({"recordId":record_id});
                    yield ProviderEvent::ToolCallStarted { call_id:call_id.clone(), tool_id:tool_id.to_owned() };
                    let reply = responder.respond(ProviderDynamicToolCall::from_definition(
                        &response, &call_id, definition, arguments.clone(),
                    )?).await?;
                    if scenario == CallbackScenario::RefusedAutomaticCompleted && tool_id == "records.automatic" {
                        assert_eq!(reply.output()["code"], "not_started_authentication_required");
                        assert_eq!(reply.output()["retryable"], false);
                    }
                    if matches!(scenario, CallbackScenario::MfaPreflightCompleted | CallbackScenario::TamperedPreflight) && tool_id == "records.automatic" {
                        assert_eq!(reply.output()["code"], "preflight_authentication_required");
                        assert_eq!(reply.output()["retryable"], false);
                    }
                    if scenario == CallbackScenario::DeniedPreflightCompleted && tool_id == "records.automatic" {
                        assert_eq!(reply.output()["code"], "preflight_authorization_denied");
                        assert_eq!(reply.output()["retryable"], false);
                    }
                    replies.lock().await.push(reply.output().clone());
                    assert!(AiApprovalRecord::query(database.pool()).fetch_all().await.unwrap().is_empty(),
                        "pending callback must not expose an approvable grant before real settlement");
                    yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                }
            }
            if scenario == CallbackScenario::TamperedResult {
                let call = AiToolCallRecord::query(database.pool()).fetch_all().await.unwrap().remove(0);
                AiToolCallRecord::update_by_id(&database, &call.id, UpdateAiToolCallRecordInput {
                    protected_result: Some(Some(serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
                        value: json!({"substituted":true}),
                    }).unwrap())),
                    ..Default::default()
                }).await.unwrap();
            }
            if scenario == CallbackScenario::TamperedPreflight {
                let call = AiToolCallRecord::query(database.pool()).fetch_all().await.unwrap().into_iter().find(|call| call.state == "execution_failed").unwrap();
                AiToolCallRecord::update_by_id(&database, &call.id, UpdateAiToolCallRecordInput {
                    execution_provenance: Some(None),
                    ..Default::default()
                }).await.unwrap();
            }
            if turn > 0 || scenario.completes() {
                yield ProviderEvent::TextDelta { text: if matches!(scenario, CallbackScenario::RefusedAutomaticCompleted | CallbackScenario::MfaPreflightCompleted) {
                    "The diagnostic read completed. The command was not started because authentication must be renewed.".to_owned()
                } else if scenario == CallbackScenario::DeniedPreflightCompleted {
                    "The diagnostic read completed. Current permission does not allow the command; renewing MFA will not grant permission.".to_owned()
                } else { "All authorized work completed.".to_owned() } };
            }
            yield ProviderEvent::Usage { input_tokens:19, output_tokens:7, cached_input_tokens:0 };
            yield ProviderEvent::ResponseCompleted { response_id:Some(response) };
        }))
    }
}

// Mutate test-owned durable rows after validation and before atomic checkpoint insertion.
// This exercises the real transaction fences without exposing a production test hook.
struct CheckpointRaceProtector {
    scenario: CallbackScenario,
    database: Database<SqliteBackend>,
}

#[async_trait]
impl AiContentProtector for CheckpointRaceProtector {
    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<ProtectedContentEnvelope, ContentProtectionError> {
        if value["checkpointKind"] == "native_completed_provider_turn_persisted" {
            let calls = AiToolCallRecord::query(self.database.pool())
                .fetch_all()
                .await
                .unwrap();
            let call = &calls[0];
            match self.scenario {
                CallbackScenario::ChangedStepVersion => {
                    let step =
                        crate::persistence::AiRunStepRecord::find_by_id(&self.database, &call.id)
                            .await
                            .unwrap()
                            .unwrap();
                    assert!(matches!(
                        crate::persistence::AiRunStepRecord::compare_and_swap(
                            &self.database,
                            &step.id,
                            step.row_version,
                            crate::persistence::AiRunStepRecordWhereInput::default(),
                            crate::persistence::UpdateAiRunStepRecordInput {
                                state: Some(call.state.clone()),
                                ..Default::default()
                            }
                        )
                        .await
                        .unwrap(),
                        ConditionalUpdateOutcome::Updated(_)
                    ));
                }
                CallbackScenario::ChangedCohort => {
                    let mut extra = call.clone();
                    extra.id = Uuid::new_v4();
                    extra.provider_call_id = "unreported-native-effect".to_owned();
                    extra.provider_response_id = Some("different-response".to_owned());
                    extra.lease_generation += 1;
                    extra.provider_call_key = "unreported-native-effect-key".to_owned();
                    let input = crate::persistence::CreateAiToolCallRecordInput {
                        id: extra.id,
                        run_id: extra.run_id,
                        provider_call_key: extra.provider_call_key,
                        provider_call_id: extra.provider_call_id,
                        provider_kind: extra.provider_kind,
                        provider_model: extra.provider_model,
                        provider_response_id: extra.provider_response_id,
                        budget_reservation_id: extra.budget_reservation_id,
                        provider_turn_index: extra.provider_turn_index,
                        tool_call_index: extra.tool_call_index,
                        tool_id: extra.tool_id,
                        tool_fingerprint: extra.tool_fingerprint,
                        provider_tool_id: None,
                        provider_tool_fingerprint: None,
                        execution_provenance: extra.execution_provenance,
                        protected_arguments: extra.protected_arguments,
                        argument_hash: extra.argument_hash,
                        protected_result: extra.protected_result,
                        protected_result_source: None,
                        payload_purged_at: extra.payload_purged_at,
                        risk: extra.risk,
                        authorization_code: extra.authorization_code,
                        authorization_policy_version: extra.authorization_policy_version,
                        authorization_state_digest: extra.authorization_state_digest,
                        disclosure_schema_fingerprint: extra.disclosure_schema_fingerprint,
                        result_classification: extra.result_classification,
                        result_egress_decision_id: extra.result_egress_decision_id,
                        result_egress_manifest_hash: extra.result_egress_manifest_hash,
                        application_audit_ref: extra.application_audit_ref,
                        approval_id: extra.approval_id,
                        idempotency_key: extra.idempotency_key,
                        correlation_id: extra.correlation_id,
                        causation_id: extra.causation_id,
                        delegation_reference: extra.delegation_reference,
                        lease_generation: extra.lease_generation,
                        state: extra.state,
                        completed_at: extra.completed_at,
                    };
                    AiToolCallRecord::insert(&self.database, input)
                        .await
                        .unwrap();
                }
                CallbackScenario::StaleLease => {
                    let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
                        .await
                        .unwrap()
                        .unwrap();
                    AiRunRecord::update_by_id(
                        &self.database,
                        &run.id,
                        crate::persistence::UpdateAiRunRecordInput {
                            lease_generation: Some(run.lease_generation + 1),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                }
                _ => {}
            }
        }
        DatabaseManagedContentProtector
            .protect(policy, context, value)
            .await
    }

    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &ContentProtectionContext,
        envelope: &ProtectedContentEnvelope,
    ) -> Result<serde_json::Value, ContentProtectionError> {
        DatabaseManagedContentProtector
            .open(policy, context, envelope)
            .await
    }
}

pub(super) struct MixedPlanner {
    pub(super) fixture: Arc<Fixture>,
    pub(super) descriptor: AiProviderSessionDescriptor,
    pub(super) broker: bool,
    pub(super) brokered_mutations: bool,
}

impl MixedPlanner {
    async fn build(
        &self,
        lease: &AiRunLease,
        continuation: Option<crate::AiAgentContinuation>,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        let mut base = plan(&self.fixture);
        let mut policy = AiToolPolicySet::new(ToolMaturity::AutonomousWrite);
        for id in ["records.read", "records.automatic"] {
            let descriptor = self
                .fixture
                .runtime
                .tool_catalog()
                .descriptor(&AiToolId::parse(id)?)
                .unwrap();
            policy.bind(AiToolPolicyBinding {
                tool_id: descriptor.id.clone(),
                fingerprint: descriptor.fingerprint.clone(),
                enabled: true,
            });
            base.request.tools.push(ModelToolDefinition {
                tool_id: id.to_owned(),
                provider_name: id.replace('.', "_"),
                fingerprint: descriptor.fingerprint.clone(),
                description: descriptor.description.clone(),
                parameters: descriptor.argument_schema.clone(),
                strict: true,
                defer_loading: false,
            });
        }
        base.budget.run_id = lease.run_id();
        base.budget.attempt_id = lease.attempt_id();
        base.budget.lease_generation = lease.lease_generation();
        base.budget.idempotency_key = format!("mixed-native:{}", lease.attempt_id());
        base.transfers[0].run_id = Some(lease.run_id());
        base.transfers[0].estimated_bytes = 16_384;
        if self.descriptor.provider_kind() == &ProviderKind::LocalHarness {
            // A harness fixes its instructions and effort at registration.
            base.request.instructions.clear();
            base.request.reasoning_effort = ModelReasoningEffort::Low;
            base.request.model = self.descriptor.provider_model().to_owned();
            base.provider_kind = ProviderKind::LocalHarness;
            base.budget.provider_kind = ProviderKind::LocalHarness;
            base.budget.model = base.request.model.clone();
            base.budget.reasoning_effort = ModelReasoningEffort::Low;
            base.transfers[0].provider_kind = ProviderKind::LocalHarness.as_str().to_owned();
            base.transfers[0].model = base.request.model.clone();
        }
        let delivery = self.broker.then(|| {
            if self.brokered_mutations {
                mixed_broker_delivery_with_mutations(&self.fixture, base.request.tools.clone())
            } else {
                mixed_broker_delivery(&self.fixture, base.request.tools.clone())
            }
        });
        if let Some(delivery) = &delivery {
            base.request.tools = delivery.current_tools();
        }
        let resumed = continuation.is_some();
        if let Some(delivery) = &delivery {
            let surface = delivery.current_surface();
            let check = |request: ModelRequest| {
                AiProviderCallPlan::new_with_classified_capability_surface(
                    base.provider_kind.clone(),
                    request,
                    base.budget.clone(),
                    base.transfers.clone(),
                    "mixed-native-coordinator",
                    &surface,
                    self.fixture.runtime.tool_catalog(),
                    &policy,
                    &self.fixture.generated_target_policy,
                )
            };
            let mut swapped = base.request.clone();
            swapped.tools[0].description.push_str(" altered");
            assert!(
                check(swapped).is_err(),
                "exact minted definitions must not be editable"
            );
            let mut omitted = base.request.clone();
            omitted.tools.pop();
            assert!(
                check(omitted).is_err(),
                "a partial surface must not pass exact binding"
            );
            assert!(
                AiProviderCallPlan::new_with_capability_surface(
                    base.provider_kind.clone(),
                    base.request.clone(),
                    base.budget.clone(),
                    base.transfers.clone(),
                    "mixed-native-coordinator",
                    &surface,
                    self.fixture.runtime.tool_catalog(),
                    &policy,
                    &self.fixture.generated_target_policy,
                )
                .is_err(),
                "legacy surface constructors must remain read-only"
            );
        }
        let provider = if let Some(delivery) = &delivery {
            let surface = delivery.current_surface();
            if let Some(continuation) = continuation {
                base.request.input.clear();
                AiProviderCallPlan::new_continuation_with_classified_capability_surface(
                    base.provider_kind,
                    base.request,
                    base.budget,
                    base.transfers,
                    "mixed-native-coordinator",
                    continuation,
                    &surface,
                    self.fixture.runtime.tool_catalog(),
                    &policy,
                    &self.fixture.generated_target_policy,
                )?
            } else {
                AiProviderCallPlan::new_with_classified_capability_surface(
                    base.provider_kind,
                    base.request,
                    base.budget,
                    base.transfers,
                    "mixed-native-coordinator",
                    &surface,
                    self.fixture.runtime.tool_catalog(),
                    &policy,
                    &self.fixture.generated_target_policy,
                )?
            }
        } else if let Some(continuation) = continuation {
            base.request.input.clear();
            AiProviderCallPlan::new_continuation_with_classified_tools(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                "mixed-native-coordinator",
                continuation,
                self.fixture.runtime.tool_catalog(),
                &policy,
                &self.fixture.generated_target_policy,
            )?
        } else {
            AiProviderCallPlan::new_with_classified_tools(
                base.provider_kind,
                base.request,
                base.budget,
                base.transfers,
                "mixed-native-coordinator",
                self.fixture.runtime.tool_catalog(),
                &policy,
                &self.fixture.generated_target_policy,
            )?
        };
        let transcript = if resumed {
            let bindings = crate::orm_provider_session::AiProviderSessionBindingRecord::query(
                self.fixture.database.pool(),
            )
            .fetch_all()
            .await
            .map_err(|_| AiError::PersistenceFailed)?;
            assert_eq!(bindings.len(), 1);
            bindings[0].transcript_fingerprint.clone()
        } else {
            "d".repeat(64)
        };
        if let Some(delivery) = &delivery {
            let swapped_session = AiSupervisedAgentTurnPlan::new_classified_native(
                provider.clone(),
                AiProviderSessionTurnPlan::new(self.descriptor.clone(), transcript.clone())?,
                automatic_mutation_route(),
                native_test_rules(self.fixture.scope.clone()),
                false,
            )?;
            assert!(
                swapped_session
                    .with_capability_delivery(delivery.clone())
                    .is_err(),
                "surface fingerprint must match the retained provider session"
            );
        }
        let descriptor = if let Some(delivery) = &delivery {
            AiProviderSessionDescriptor::new(
                ProviderKind::OpenAiCompatible,
                "mock-profile",
                "mock-model",
                delivery.session_binding().fingerprint(),
                "mock/v1",
                "b".repeat(64),
            )?
        } else {
            self.descriptor.clone()
        };
        let plan = AiSupervisedAgentTurnPlan::new_classified_native(
            provider,
            AiProviderSessionTurnPlan::new(descriptor, transcript)?,
            automatic_mutation_route(),
            native_test_rules(self.fixture.scope.clone()),
            false,
        )?;
        if let Some(delivery) = delivery {
            plan.with_capability_delivery(delivery)
        } else {
            Ok(plan)
        }
    }
}

pub(super) fn mixed_broker_delivery(
    fixture: &Fixture,
    definitions: Vec<ModelToolDefinition>,
) -> AiCapabilityDeliveryTurn {
    let (semantics, query_catalog) = generated_query_catalog();
    let index = Arc::new(
        AiCapabilityIndex::compile(
            GraphqlExecutionTargetId::parse("generated-read-application").unwrap(),
            query_catalog.finished_schema_fingerprint(),
            &semantics,
            Some(&query_catalog),
            None,
            None,
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .unwrap(),
    );
    broker_delivery_over(
        fixture,
        index,
        definitions,
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).unwrap(),
    )
}

/// A fixed-broker delivery over the generated `CreateRecord` mutation, with
/// mutations brokered.
fn mixed_broker_delivery_with_mutations(
    fixture: &Fixture,
    definitions: Vec<ModelToolDefinition>,
) -> AiCapabilityDeliveryTurn {
    let (semantics, mutation_catalog) = fixture
        .mutation_catalog
        .as_ref()
        .expect("mutation catalogue");
    let index = Arc::new(
        AiCapabilityIndex::compile(
            GraphqlExecutionTargetId::parse("generated-application").unwrap(),
            mutation_catalog.finished_schema_fingerprint(),
            semantics,
            None,
            Some(mutation_catalog),
            None,
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .unwrap(),
    );
    broker_delivery_over(
        fixture,
        index,
        definitions,
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .unwrap()
            .with_brokered_mutations(),
    )
}

fn broker_delivery_over(
    fixture: &Fixture,
    index: Arc<AiCapabilityIndex>,
    definitions: Vec<ModelToolDefinition>,
    session: AiCapabilityBrokerSession,
) -> AiCapabilityDeliveryTurn {
    let index_set = AiCapabilityIndexSet::compile([index.clone()]).unwrap();
    let broker = Arc::new(
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(BrokerCurrentIndex(index)),
            Arc::new(BrokerAuthority {
                allowed: AtomicBool::new(true),
                policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
            }),
            Arc::new(SystemClock),
            Duration::seconds(30),
        )
        .unwrap(),
    );
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        index_set.fingerprint(),
        definitions.iter().map(|d| d.fingerprint.clone()).collect(),
        "test-provider-projection-v1",
        "mock-model",
        ModelReasoningEffort::Unspecified,
        "a".repeat(64),
    )
    .unwrap();
    AiCapabilityDeliveryTurn::select(
        &ProviderCapabilities {
            custom_tools: true,
            capability_delivery_modes: [AiCapabilityDeliveryMode::FixedBroker]
                .into_iter()
                .collect(),
            ..Default::default()
        },
        index_set.fingerprint(),
        definitions,
        true,
        binding,
        broker,
        session,
    )
    .unwrap()
}

#[tokio::test]
async fn native_coordinator_fixed_broker_survives_mixed_approval_without_replay() {
    Box::pin(native_coordinator_lifecycle(CallbackScenario::FixedBroker)).await;
}

#[async_trait]
impl AiSupervisedAgentTurnPlanner for MixedPlanner {
    async fn initial_plan(&self, lease: &AiRunLease) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        self.build(lease, None).await
    }
    async fn continuation_plan(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        continuation: crate::AiAgentContinuation,
    ) -> Result<AiSupervisedAgentTurnPlan, AiError> {
        assert_eq!(provider_turns, 1);
        self.build(lease, Some(continuation)).await
    }
}

#[tokio::test]
async fn native_coordinator_retained_mixed_turn_parks_then_resumes_only_pending_effect() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::MixedApproval,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_schema_invalid_read_accounts_once_and_continues() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::InvalidReadFirst,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_schema_invalid_mutation_denies_without_effect_or_approval() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::InvalidMutation,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_completed_automatic_turn_persists_final_output() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::AutomaticCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_trusted_refusal_allows_read_and_meaningful_final_output() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::RefusedAutomaticCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_completed_turn_counts_failed_read_once() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::FailedReadCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_completed_fixed_broker_turn_counts_all_callbacks() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::BrokerCompleted,
    ))
    .await;
}

/// A generated mutation reached through the fixed broker runs once as itself
/// and the completed native turn's evidence binds the broker execute call.
#[tokio::test]
async fn native_coordinator_completed_fixed_broker_mutation_turn() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::BrokeredMutationCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_completed_read_only_turn() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::ReadOnlyCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_completed_empty_turn() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::EmptyCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_completed_evidence_tamper_and_transaction_fences_deny_without_replay() {
    for scenario in [
        CallbackScenario::TamperedResult,
        CallbackScenario::ChangedStepVersion,
        CallbackScenario::ChangedCohort,
        CallbackScenario::StaleLease,
    ] {
        Box::pin(native_coordinator_lifecycle(scenario)).await;
    }
}

async fn assert_retry_does_not_complete(
    coordinator: &AiSupervisedAgentCoordinator,
    lease: &AiRunLease,
) {
    let retry = Box::pin(coordinator.execute_claimed(lease)).await;
    assert!(!matches!(
        retry,
        Ok(AiSupervisedAgentRunOutcome::Completed { .. })
    ));
}

pub(super) struct NativeCoordinator {
    pub(super) coordinator: AiSupervisedAgentCoordinator,
    pub(super) approvals: OrmAiApprovalService,
    pub(super) checkpoints: Arc<OrmAiCoordinatorCheckpointService>,
}

/// A supervised coordinator with native tools and retained sessions over the
/// fixture, whose session, checkpoint and output services use `resolver`.
pub(super) fn native_coordinator(
    fixture: &Arc<Fixture>,
    resolver: Arc<dyn CurrentPrincipalResolver>,
    checkpoint_protector: Arc<dyn AiContentProtector>,
    planner: Arc<dyn AiSupervisedAgentTurnPlanner>,
) -> NativeCoordinator {
    let sessions = Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            resolver.clone(),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .unwrap(),
    );
    let (_, approvals) = consequential_test_service(fixture);
    let consequential = OrmAiConsequentialToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        approvals.clone(),
        Arc::new(PreviewBuilder),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            8_192,
            16_384,
            4,
            8,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .unwrap(),
    );
    let consequential = Arc::new(
        consequential
            .with_provider_session_service(sessions.clone())
            .with_rule_resolver(Arc::new(NativeTestRuleResolver)),
    );
    // This fixture can prepend a rejected read to the four mixed callbacks.
    // Keep application admission aligned with its eight-call coordinator limit.
    let applications = Arc::new(OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            8_192,
            16_384,
            4,
            8,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .unwrap(),
    ));
    let checkpoints = Arc::new(OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        resolver.clone(),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        checkpoint_protector,
        Arc::new(NativeTestRuleResolver),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::seconds(30)).unwrap(),
    ));
    let executor = Arc::new(AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    ));
    let output = Arc::new(OrmAiProviderOutputService::new(
        fixture.run_service.clone(),
        resolver.clone(),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(SystemClock),
        Default::default(),
    ));
    let resume = Arc::new(OrmAiSupervisedResumeService::new(
        fixture.run_service.clone(),
        checkpoints.clone(),
        consequential.clone(),
    ));
    let coordinator = AiSupervisedAgentCoordinator::new(
        Arc::new(fixture.run_service.clone()),
        executor,
        output,
        checkpoints.clone(),
        checkpoints.clone(),
        consequential.clone(),
        applications.clone(),
        resume,
        Arc::new(NativeTestRuleResolver),
        planner,
        Arc::new(SystemClock),
        AiSupervisedAgentCoordinatorLimits::new(
            AiAgentLoopLimits::new(4, 8).unwrap(),
            Duration::seconds(1),
            Duration::minutes(5),
            false,
        )
        .unwrap(),
    )
    .with_provider_session_service(sessions)
    .with_classified_native_tools(applications, consequential, checkpoints.clone());
    NativeCoordinator {
        coordinator,
        approvals,
        checkpoints,
    }
}

async fn native_coordinator_lifecycle(scenario: CallbackScenario) {
    let provider = Arc::new(MixedRetainedProvider {
        scenario,
        ..Default::default()
    });
    let fixture = Arc::new(
        Box::pin(
            fixture_with_optional_provider_and_automatic_static_with_start(
                MockProvider::new(Vec::new()),
                Arc::new(AllowAccess),
                (scenario == CallbackScenario::BrokeredMutationCompleted)
                    .then_some(AiMutationExecutionPolicy::Automatic),
                Some(provider.clone()),
                true,
                false,
            ),
        )
        .await,
    );
    if scenario == CallbackScenario::RefusedAutomaticCompleted {
        fixture.refusal.store(1, Ordering::SeqCst);
    }
    *provider.database.lock().unwrap() = Some(fixture.database.clone());
    super::parked_supervised_resume_tests::insert_input_message(&fixture).await;
    let planner = Arc::new(MixedPlanner {
        fixture: fixture.clone(),
        broker: scenario.broker(),
        brokered_mutations: scenario == CallbackScenario::BrokeredMutationCompleted,
        descriptor: AiProviderSessionDescriptor::new(
            ProviderKind::OpenAiCompatible,
            "mock-profile",
            "mock-model",
            "a".repeat(64),
            "mock/v1",
            "b".repeat(64),
        )
        .unwrap(),
    });
    let NativeCoordinator {
        coordinator,
        approvals,
        checkpoints,
    } = native_coordinator(
        &fixture,
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(CheckpointRaceProtector {
            scenario,
            database: fixture.database.clone(),
        }),
        planner,
    );
    let waiting = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(coordinator.execute_claimed(&fixture.lease)),
    )
    .await
    .unwrap();
    if scenario == CallbackScenario::StreamLimited {
        assert!(
            matches!(
                waiting,
                Ok(AiSupervisedAgentRunOutcome::RecoveryRequired { .. })
            ),
            "rate limit after turn dispatch has no no-effect proof: {waiting:?}"
        );
        assert_eq!(provider.turns.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        assert!(provider.live.lock().unwrap().is_none());
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![crate::AiProviderRunCloseReason::RecoveryRequired]
        );
        return;
    }
    if scenario == CallbackScenario::AdmissionLimited {
        assert!(
            matches!(
                waiting,
                Ok(AiSupervisedAgentRunOutcome::Failed {
                    provider_turns: 0,
                    total_tool_calls: 0
                })
            ),
            "pre-business capacity refusal is certain: {waiting:?}"
        );
        assert_eq!(provider.turns.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        assert!(provider.live.lock().unwrap().is_none());
        assert!(
            crate::orm_provider_session::AiProviderSessionBindingRecord::query(
                fixture.database.pool()
            )
            .fetch_all()
            .await
            .unwrap()
            .is_empty()
        );
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "failed");
        assert_eq!(
            run.error_code.as_deref(),
            Some("provider_pre_transport_failed")
        );
        return;
    }
    assert!(
        provider.live.lock().unwrap().is_none(),
        "each settled coordinator invocation releases its live process"
    );
    if scenario.rejects_completion() {
        assert!(
            !matches!(
                waiting,
                Ok(AiSupervisedAgentRunOutcome::Completed { .. })
                    | Ok(AiSupervisedAgentRunOutcome::WaitingApproval { .. })
            ),
            "{scenario:?} unexpectedly finalized: {waiting:?}"
        );
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            usize::from(scenario != CallbackScenario::TamperedPreflight)
        );
        assert_eq!(provider.turns.load(Ordering::SeqCst), 1);
        let rows = crate::persistence::AiRunCheckpointRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap();
        assert!(
            rows.iter()
                .all(|row| row.checkpoint_kind != "native_completed_provider_turn_persisted")
        );
        Box::pin(assert_retry_does_not_complete(&coordinator, &fixture.lease)).await;
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            usize::from(scenario != CallbackScenario::TamperedPreflight),
            "uncertainty must not replay a completed effect"
        );
        assert_eq!(provider.turns.load(Ordering::SeqCst), 1);
        return;
    }
    if scenario.completes() {
        let outcome = waiting.expect("completed native turn should persist");
        let expected_calls = match scenario {
            CallbackScenario::EmptyCompleted => 0,
            CallbackScenario::ReadOnlyCompleted => 1,
            CallbackScenario::FailedReadCompleted => 3,
            CallbackScenario::BrokerCompleted => 5,
            CallbackScenario::BrokeredMutationCompleted => 3,
            _ => 2,
        };
        assert!(
            matches!(outcome, AiSupervisedAgentRunOutcome::Completed { provider_turns:1, total_tool_calls, .. } if total_tool_calls == expected_calls),
            "completed native callback turn must retain its final output: {outcome:?}"
        );
        assert_eq!(provider.turns.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.completed_executions.load(Ordering::SeqCst),
            usize::from(!matches!(
                scenario,
                CallbackScenario::ReadOnlyCompleted
                    | CallbackScenario::EmptyCompleted
                    | CallbackScenario::BrokeredMutationCompleted
                    | CallbackScenario::RefusedAutomaticCompleted
                    | CallbackScenario::MfaPreflightCompleted
                    | CallbackScenario::DeniedPreflightCompleted
            )) + usize::from(scenario.broker())
        );
        assert!(
            AiApprovalRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
        let calls = AiToolCallRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(calls.len(), expected_calls as usize);
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.state == "execution_failed")
                .count(),
            usize::from(matches!(
                scenario,
                CallbackScenario::FailedReadCompleted
                    | CallbackScenario::RefusedAutomaticCompleted
                    | CallbackScenario::MfaPreflightCompleted
                    | CallbackScenario::DeniedPreflightCompleted
            ))
        );
        assert!(calls.iter().all(|call| call.completed_at.is_some()));
        // Every mutation the provider started is on the run, also one that
        // came through the broker or was refused later. A refusal before the
        // start is not.
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            run.effect_free_generation,
            Some(
                if matches!(
                    scenario,
                    CallbackScenario::ReadOnlyCompleted
                        | CallbackScenario::EmptyCompleted
                        | CallbackScenario::MfaPreflightCompleted
                        | CallbackScenario::DeniedPreflightCompleted
                ) {
                    run.lease_generation
                } else {
                    0
                }
            )
        );
        let rows = crate::persistence::AiRunCheckpointRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap();
        if expected_calls > 0 {
            let checkpoint = rows
                .iter()
                .find(|row| row.checkpoint_kind == "native_completed_provider_turn_persisted")
                .expect("separate evidence-only native checkpoint");
            let ProtectedContentEnvelope::DatabaseManaged { value } =
                serde_json::from_value(checkpoint.protected_state.clone().unwrap()).unwrap()
            else {
                panic!("fixture protection mode")
            };
            assert_eq!(value["totalToolCalls"], expected_calls);
            assert_eq!(
                value["nativeCompletedOutcomes"].as_array().unwrap().len(),
                expected_calls as usize
            );
            assert_eq!(
                value["completedTools"].as_array().unwrap().len(),
                expected_calls as usize
            );
            for (index, outcome) in value["nativeCompletedOutcomes"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
            {
                let call = calls
                    .iter()
                    .find(|call| call.tool_call_index == index as i64)
                    .unwrap();
                assert_eq!(outcome["callIndex"], index);
                assert_eq!(outcome["providerCallId"], call.provider_call_id);
                assert_eq!(outcome["toolCallId"], call.id.to_string());
                assert_eq!(outcome["kind"], "Application");
            }
            assert!(value["continuation"].is_null());
            assert!(
                matches!(
                    Box::pin(checkpoints.adopt_classified_mutation_batch(
                        &fixture.lease.test_with_checkpoint(checkpoint.id)
                    ))
                    .await,
                    Err(AiError::Conflict)
                ),
                "completed effects are never adoption work"
            );
        }
        Box::pin(assert_retry_does_not_complete(&coordinator, &fixture.lease)).await;
        assert_eq!(
            provider.turns.load(Ordering::SeqCst),
            1,
            "completed turn cannot be replayed"
        );
        let messages = AiMessageRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.message_role == "assistant"
                    && message.completion_state == "complete")
                .count(),
            1
        );
        return;
    }
    if scenario == CallbackScenario::InvalidMutation {
        if let Ok(outcome) = &waiting {
            assert!(!matches!(
                outcome,
                AiSupervisedAgentRunOutcome::Completed { .. }
                    | AiSupervisedAgentRunOutcome::WaitingApproval { .. }
            ));
        }
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        assert_eq!(
            provider.invalid_mutations_rejected.load(Ordering::SeqCst),
            1
        );
        assert_eq!(provider.turns.load(Ordering::SeqCst), 1);
        assert!(provider.replies.lock().await.is_empty());
        assert!(
            AiToolCallRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            AiApprovalRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            crate::persistence::AiNativeApprovalCandidateRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
        return;
    }
    let waiting = waiting.unwrap();
    let extra_read = usize::from(scenario == CallbackScenario::InvalidReadFirst);
    let broker_executions = usize::from(scenario == CallbackScenario::FixedBroker);
    let broker_calls = 3 * broker_executions;
    let expected_calls = 4 + extra_read + broker_calls;
    let AiSupervisedAgentRunOutcome::WaitingApproval {
        approval_id,
        provider_turns,
        total_tool_calls,
        ..
    } = waiting
    else {
        panic!(
            "expected durable native approval wait: {waiting:?}; provider turns={}, created={}, replies={:?}",
            provider.turns.load(Ordering::SeqCst),
            provider.created.load(Ordering::SeqCst),
            provider.replies.lock().await
        )
    };
    assert_eq!(
        (provider_turns, total_tool_calls),
        (1, expected_calls as u32)
    );
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        1 + broker_executions
    );
    let replies = provider.replies.lock().await.clone();
    assert_eq!(replies.len(), expected_calls);
    let replies = &replies[extra_read + broker_calls..];
    assert_eq!(replies[1]["status"], "ApprovalPending");
    assert_eq!(replies[2]["status"], "ConsequentialCallsPaused");
    assert_eq!(replies[1]["effectExecuted"], false);
    assert_eq!(replies[2]["retryAllowed"], false);
    let calls = AiToolCallRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(calls.len(), expected_calls);
    let mut indices = calls
        .iter()
        .map(|call| call.tool_call_index)
        .collect::<Vec<_>>();
    indices.sort_unstable();
    assert_eq!(indices, (0..expected_calls as i64).collect::<Vec<_>>());
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.state == "execution_failed")
            .count(),
        extra_read
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.state == "completed")
            .count(),
        2 + broker_calls
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.state == "control_blocked")
            .count(),
        1
    );
    let binding =
        crate::orm_provider_session::AiProviderSessionBindingRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap();
    assert_eq!(binding.len(), 1);
    assert_eq!(binding[0].state, "parked_wait");
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
        .await
        .unwrap()
        .unwrap();
    approvals
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: approval.id,
                decision: AiApprovalDecision::Approve,
                expected_version: approval.row_version,
            },
        )
        .await
        .unwrap();
    let claim = fixture
        .run_service
        .claim_next_approved("coordinator-native-resume")
        .await
        .unwrap()
        .unwrap();
    let completed = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        Box::pin(coordinator.execute_approved_claim(&claim)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(
            completed,
            AiSupervisedAgentRunOutcome::Completed {
                provider_turns: 2,
                total_tool_calls,
                ..
            } if total_tool_calls == expected_calls as u32
        ),
        "{completed:?}"
    );
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        2 + broker_executions
    );
    assert_eq!(provider.turns.load(Ordering::SeqCst), 2);
    assert_eq!(provider.created.load(Ordering::SeqCst), 1);
    assert!(provider.live.lock().unwrap().is_none());
    assert_eq!(
        *provider.closed.lock().unwrap(),
        vec![
            crate::AiProviderRunCloseReason::Parked,
            crate::AiProviderRunCloseReason::Completed
        ]
    );
    assert_eq!(provider.replies.lock().await.len(), expected_calls);
    let calls = AiToolCallRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(calls.len(), expected_calls);
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.state == "execution_failed")
            .count(),
        extra_read
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.state == "completed")
            .count(),
        3 + broker_calls
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.state == "control_blocked")
            .count(),
        1
    );
    let budgets = AiBudgetReservationRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(budgets.len(), 2);
    assert!(budgets.iter().all(|budget| budget.state == "committed"));
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval.consumed_uses, 1);
    assert!(coordinator.execute_approved_claim(&claim).await.is_err());
    assert_eq!(
        fixture.completed_executions.load(Ordering::SeqCst),
        2 + broker_executions
    );
}

#[tokio::test]
async fn native_coordinator_pre_dispatch_capacity_refusal_is_certain_without_effects() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::AdmissionLimited,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_rate_limit_after_dispatch_remains_uncertain() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::StreamLimited,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_mfa_preflight_allows_diagnostic_read_and_final_answer() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::MfaPreflightCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_permission_preflight_is_distinct_from_mfa_and_can_finish() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::DeniedPreflightCompleted,
    ))
    .await;
}

#[tokio::test]
async fn native_coordinator_preflight_code_without_owned_receipt_cannot_finalize_or_replay() {
    Box::pin(native_coordinator_lifecycle(
        CallbackScenario::TamperedPreflight,
    ))
    .await;
}
