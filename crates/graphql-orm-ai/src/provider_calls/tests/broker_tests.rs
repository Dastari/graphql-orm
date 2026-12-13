//! Fixed-broker round trips through ordinary tool authorization.

use super::*;

pub(super) fn broker_provider_result(
    lease: &AiRunLease,
    previous_response_id: Option<String>,
    response_id: &str,
    call_id: &str,
    definition: &ModelToolDefinition,
    arguments: serde_json::Value,
) -> AiProviderCallResult {
    let mut result = AiProviderCallResult::test_result(
        lease,
        previous_response_id,
        response_id,
        vec![(call_id, definition.tool_id.as_str(), arguments)],
    );
    result.request_snapshot.tools = vec![definition.clone()];
    result.tool_calls[0].provider_name = definition.provider_name.clone();
    result.tool_calls[0].tool_fingerprint = definition.fingerprint.clone();
    result
}

pub(super) async fn commit_broker_provider_budget(
    fixture: &Fixture,
    result: AiProviderCallResult,
) -> AiProviderCallResult {
    let now = OffsetDateTime::now_utc();
    let reservation = AiBudgetReservationRecord::insert(
        &fixture.database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: json!([]),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            principal_kind: "user".to_owned(),
            principal_subject: fixture.principal.subject().to_owned(),
            session_id: fixture.lease.session_id().0,
            run_id: fixture.lease.run_id().0,
            attempt_id: fixture.lease.attempt_id(),
            lease_generation: fixture.lease.lease_generation(),
            provider_kind: result.provider_kind().as_str().to_owned(),
            provider_model: result.provider_model().to_owned(),
            reasoning_effort: ModelReasoningEffort::Unspecified.as_str().to_owned(),
            pricing_policy_version: "broker-test-pricing-v1".to_owned(),
            reserved_input_tokens: 1,
            reserved_output_tokens: 1,
            reserved_tool_units: 0,
            reserved_image_units: 0,
            reserved_cost_microunits: 1,
            reserved_runs: 1,
            actual_input_tokens: Some(1),
            actual_cached_input_tokens: Some(0),
            actual_output_tokens: Some(1),
            actual_tool_units: Some(0),
            actual_image_units: Some(0),
            actual_cost_microunits: Some(1),
            actual_runs: Some(1),
            idempotency_key: format!(
                "broker-test-provider-turn-{}",
                result
                    .provider_response_id()
                    .expect("broker result should have a response ID")
            ),
            state: "committed".to_owned(),
            expires_at: (now + Duration::hours(1)).unix_timestamp(),
            reconciled_at: Some(now.unix_timestamp()),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("broker test provider budget should commit");
    result.test_with_budget_reservation(AiBudgetReservationId(reservation.id))
}

struct BrokerTurnTestHarness<'a> {
    fixture: &'a Fixture,
    checkpoint_service: &'a OrmAiCoordinatorCheckpointService,
    tool_service: &'a OrmAiApplicationToolCallService,
    route: &'a AiToolResultEgressRoute,
    delivery: &'a AiCapabilityDeliveryTurn,
}

impl BrokerTurnTestHarness<'_> {
    async fn persist_and_execute(
        &self,
        guard: &mut AiAgentLoopGuard,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        provider_results: &[&AiProviderCallResult],
    ) -> (AiPersistedApplicationToolCall, AiRunLease) {
        let AiAgentLoopTurn::ToolCalls {
            provider_turn_index,
            call_count,
        } = guard
            .observe_provider_turn(provider_result)
            .expect("broker provider turn should bind to the loop")
        else {
            panic!("broker provider turn must request one tool")
        };
        assert_eq!(call_count, 1);
        let total_tool_calls = usize::try_from(guard.total_tool_calls())
            .expect("bounded tool-call count should fit usize");
        let tool_calls_before_turn = total_tool_calls
            .checked_sub(call_count)
            .expect("observed broker calls should include the current turn");
        let (rules, usage) = test_rule_checkpoint(
            &self.fixture.scope,
            provider_results,
            tool_calls_before_turn,
        );
        let checkpointed_lease = self
            .checkpoint_service
            .persist_provider_turn(
                lease,
                provider_result,
                &self.fixture.scope,
                "capability-broker-test",
                self.route,
                &rules,
                usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("broker provider result should checkpoint");
        let context = AiApplicationToolCallContext::new(
            provider_turn_index,
            0,
            self.fixture.scope.clone(),
            "capability-broker-test",
            provider_result
                .provider_response_id()
                .expect("broker response should have an ID"),
        )
        .expect("broker context should validate");
        let persisted = self
            .tool_service
            .execute_capability_broker_call(
                &checkpointed_lease,
                provider_result,
                context,
                self.route.clone(),
                self.delivery,
            )
            .await
            .expect("broker call should have one durable outcome");
        guard
            .observe_tool_result(&persisted)
            .expect("durable broker result should bind to the provider call");
        let continuation = guard
            .continuation()
            .expect("one durable broker result should permit continuation");
        let original = continuation.checkpoint_value();
        let continuation = match continuation.task_context_state().unwrap() {
            crate::AiAgentContinuationTaskContextState::Ordinary => continuation,
            _ => panic!("ordinary broker continuation must not prepare native task context"),
        };
        assert_eq!(continuation.checkpoint_value(), original);
        let total_tool_calls = usize::try_from(guard.total_tool_calls())
            .expect("bounded tool-call count should fit usize");
        let (_, usage) =
            test_rule_checkpoint(&self.fixture.scope, provider_results, total_tool_calls);
        let batch_lease = self
            .checkpoint_service
            .persist_tool_batch(
                persisted.lease(),
                provider_result,
                std::slice::from_ref(&persisted),
                &continuation,
                &self.fixture.scope,
                "capability-broker-test",
                self.route,
                &rules,
                usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
            .expect("broker tool batch should checkpoint");
        let adopted = self
            .checkpoint_service
            .adopt_tool_batch(&batch_lease)
            .await
            .expect("broker tool batch should reauthorize")
            .expect("broker tool batch should remain adoptable");
        let ready_lease = self
            .checkpoint_service
            .consume_before_provider(&batch_lease, adopted.checkpoint_id())
            .await
            .expect("broker checkpoint should consume exactly once");
        (persisted, ready_lease)
    }
}

pub(super) fn broker_output(call: &AiPersistedApplicationToolCall) -> &serde_json::Value {
    match call
        .model_input()
        .expect("broker result should be model-visible")
    {
        ModelInputBlock::ToolResult { output, .. } => output,
        _ => panic!("broker result must be a tool result"),
    }
}

#[tokio::test]
async fn fixed_broker_round_trip_is_durable_and_executes_through_the_ordinary_resolver() {
    fixed_broker_round_trip(GENERATED_QUERY_SDL).await;
}

#[tokio::test]
async fn fixed_broker_refuses_to_send_discovery_from_a_stale_typed_index() {
    let stale_sdl =
        GENERATED_QUERY_SDL.replace("subject: String!", "subject: String!, version: Int");
    fixed_broker_round_trip(&stale_sdl).await;
}

async fn fixed_broker_round_trip(index_sdl: &str) {
    let fixture = fixture(Vec::new()).await;
    let (semantics, query_catalog) = generated_query_catalog_for_sdl(index_sdl);
    let capability_index = Arc::new(
        AiCapabilityIndex::compile(
            GraphqlExecutionTargetId::parse("generated-read-application")
                .expect("generated target should validate"),
            query_catalog.finished_schema_fingerprint(),
            &semantics,
            Some(&query_catalog),
            None,
            None,
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .expect("generated capability index should compile"),
    );
    let generated_id = fixture
        .generated_query_id
        .as_ref()
        .expect("fixture should register the generated query");
    let generated_definition = fixture
        .runtime
        .tool_catalog()
        .query_capability_model_definition(generated_id, capability_provider_alias(generated_id))
        .expect("registered generated query should project");
    let broker = Arc::new(
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(BrokerCurrentIndex(Arc::clone(&capability_index))),
            Arc::new(BrokerAuthority {
                allowed: AtomicBool::new(true),
                policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
            }),
            Arc::new(SystemClock),
            Duration::seconds(30),
        )
        .expect("capability broker should validate"),
    );
    let capability_index_set = AiCapabilityIndexSet::compile([Arc::clone(&capability_index)])
        .expect("capability index set should compile");
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        capability_index_set.fingerprint(),
        BTreeSet::new(),
        "test-provider-projection-v1",
        "coordinator-test-model",
        ModelReasoningEffort::Unspecified,
        "f".repeat(64),
    )
    .expect("provider capability binding should validate");
    let capabilities = ProviderCapabilities {
        custom_tools: true,
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
        ..ProviderCapabilities::default()
    };
    let delivery = AiCapabilityDeliveryTurn::select(
        &capabilities,
        capability_index_set.fingerprint(),
        vec![generated_definition],
        true,
        binding,
        broker,
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .expect("broker session should validate"),
    )
    .expect("fixed broker delivery should select");
    let definitions = delivery.current_tools();
    let discover_definition = definitions
        .iter()
        .find(|definition| definition.tool_id == AI_CAPABILITY_DISCOVER_TOOL_ID)
        .expect("fixed broker should offer discovery");
    let describe_definition = definitions
        .iter()
        .find(|definition| definition.tool_id == AI_CAPABILITY_DESCRIBE_TOOL_ID)
        .expect("fixed broker should offer describe");
    let execute_definition = definitions
        .iter()
        .find(|definition| definition.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
        .expect("fixed broker should offer execute");
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_capability_broker_result",
        "none",
        "egress-v1",
    )
    .expect("broker result route should validate");
    let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(TestRuleResolver::default()),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
            .expect("checkpoint limits should validate"),
    );
    let tool_service = OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            16_384,
            256 * 1_024,
            8,
            8,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("tool limits should validate"),
    );
    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(8, 8).expect("broker loop limits should validate"),
    );
    let broker_turns = BrokerTurnTestHarness {
        fixture: &fixture,
        checkpoint_service: &checkpoint_service,
        tool_service: &tool_service,
        route: &route,
        delivery: &delivery,
    };

    let discover = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &fixture.lease,
            None,
            "broker-response-1",
            "broker-discover-call",
            discover_definition,
            json!({
                "text": "reviewed generated record",
                "namespace": "generated-read",
                "kind": "generated_query",
                "entityOrClass": null,
                "maximumResults": 1
            }),
        ),
    )
    .await;
    let (discover_call, lease) = broker_turns
        .persist_and_execute(&mut guard, &fixture.lease, &discover, &[&discover])
        .await;
    if index_sdl != GENERATED_QUERY_SDL {
        let output = broker_output(&discover_call);
        assert_eq!(output["code"], "capability_stale");
        assert!(output.get("candidates").is_none());
        assert!(output.get("signature").is_none());
        assert!(output.get("signatures").is_none());
        // Seed a genuine run-bound loaded reference into the delivery
        // session via the unbound broker so the execute step exercises
        // the runtime-bound broker guard rather than unknown-reference
        // rejection.
        let stale_run = crate::AiCapabilityRunBinding::from_lease(
            &lease,
            discover.provider_kind().clone(),
            delivery.session_binding(),
        );
        let unbound_discover = delivery
            .broker()
            .dispatch_discover(
                lease.principal_reference(),
                &stale_run,
                delivery.session(),
                &json!({
                    "text": "reviewed generated record",
                    "namespace": "generated-read",
                    "kind": "generated_query",
                    "entityOrClass": null,
                    "maximumResults": 1
                }),
            )
            .await
            .expect("unbound broker issues candidate from stale index");
        let candidate = &unbound_discover["candidates"][0];
        let unbound_describe = delivery
            .broker()
            .dispatch_describe(
                lease.principal_reference(),
                &stale_run,
                delivery.session(),
                &json!({
                    "capabilityId": candidate["capabilityId"],
                    "candidateReference": candidate["candidateReference"]
                }),
            )
            .await
            .expect("unbound broker issues a genuine loaded reference");
        let real_loaded_reference = unbound_describe.loaded_reference().to_owned();
        let execute = commit_broker_provider_budget(
            &fixture,
            broker_provider_result(
                &lease,
                Some("broker-response-1".to_owned()),
                "broker-response-2",
                "broker-execute-call",
                execute_definition,
                json!({
                    "loadedReference": real_loaded_reference,
                    "arguments": [{"name": "recordId", "value": "record-42"}],
                    "selections": ["recordId", "subject"],
                    "relationshipArguments": [],
                    "relationshipMaximumItems": [],
                    "maximumItems": null
                }),
            ),
        )
        .await;
        let (execute_call, _lease) = broker_turns
            .persist_and_execute(&mut guard, &lease, &execute, &[&discover, &execute])
            .await;
        let execute_output = broker_output(&execute_call);
        assert!(execute_output.get("data").is_none());
        assert_eq!(execute_output["code"], "selection_stale");
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
        return;
    }
    let candidate = &broker_output(&discover_call)["candidates"][0];
    // Broker version 2 discovers the entity; its one operation is the
    // registered generated root, which execute resolves without naming.
    assert_eq!(candidate["kind"], "generated_entity");
    assert_eq!(
        capability_index
            .entity_entry_of(generated_id)
            .map(|entity| entity.id.as_str()),
        candidate["capabilityId"].as_str()
    );
    assert_eq!(candidate["operations"].as_array().map(Vec::len), Some(1));

    let describe = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &lease,
            Some("broker-response-1".to_owned()),
            "broker-response-2",
            "broker-describe-call",
            describe_definition,
            json!({
                "capabilityId": candidate["capabilityId"],
                "candidateReference": candidate["candidateReference"]
            }),
        ),
    )
    .await;
    let (describe_call, lease) = broker_turns
        .persist_and_execute(&mut guard, &lease, &describe, &[&discover, &describe])
        .await;
    let loaded_reference = broker_output(&describe_call)["loadedReference"]
        .as_str()
        .expect("description should carry an opaque loaded reference")
        .to_owned();

    // A model-added bound for an unsupported relationship must fail
    // before execution, persist a content-free correction, and permit a
    // fresh corrected call through the same checkpoint/egress path.
    let invalid = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &lease,
            Some("broker-response-2".to_owned()),
            "broker-response-invalid",
            "broker-invalid-call",
            execute_definition,
            json!({
                "loadedReference": loaded_reference,
                "arguments": [{"name": "recordId", "value": "record-42"}],
                "selections": ["recordId", "subject"],
                "relationshipArguments": [],
                "relationshipMaximumItems": [{"path": "sensitive_model_value", "maximumItems": 10}],
                "maximumItems": null
            }),
        ),
    )
    .await;
    let (invalid_call, lease) = broker_turns
        .persist_and_execute(
            &mut guard,
            &lease,
            &invalid,
            &[&discover, &describe, &invalid],
        )
        .await;
    let correction = broker_output(&invalid_call);
    assert_eq!(correction["code"], "invalid_arguments");
    assert_eq!(correction["version"], 2);
    assert!(
        correction["correction"]
            .as_str()
            .unwrap()
            .contains("send relationshipMaximumItems as an empty array")
    );
    assert!(!correction.to_string().contains("sensitive_model_value"));
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);

    let execute = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &lease,
            Some("broker-response-invalid".to_owned()),
            "broker-response-3",
            "broker-execute-call",
            execute_definition,
            json!({
                "loadedReference": loaded_reference,
                "arguments": [{"name": "recordId", "value": "record-42"}],
                "selections": ["recordId", "subject"],
                "relationshipArguments": [],
                "relationshipMaximumItems": [],
                "maximumItems": null
            }),
        ),
    )
    .await;
    let (execute_call, _lease) = broker_turns
        .persist_and_execute(
            &mut guard,
            &lease,
            &execute,
            &[&discover, &describe, &invalid, &execute],
        )
        .await;
    let execute_output = broker_output(&execute_call);
    assert_eq!(
        execute_output["data"]["GeneratedRecord"]["recordId"], "record-42",
        "unexpected broker execute output: {execute_output}"
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    let amplification = delivery.amplification();
    assert_eq!(amplification.discover_calls, 1);
    assert_eq!(amplification.describe_calls, 1);
    assert_eq!(amplification.execute_calls, 2);
    assert_eq!(amplification.total_calls(), 4);

    let rows = AiToolCallRecord::query(fixture.database.pool())
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(10)
        .fetch_all()
        .await
        .expect("broker tool rows should load");
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows.iter().filter(|row| row.state == "completed").count(),
        3
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.state == "execution_failed"
                && row.authorization_code.as_deref() == Some("invalid_arguments"))
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .map(|row| row.tool_id.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            AI_CAPABILITY_DISCOVER_TOOL_ID,
            AI_CAPABILITY_DESCRIBE_TOOL_ID,
            AI_CAPABILITY_EXECUTE_TOOL_ID,
        ])
    );
}

#[tokio::test]
async fn fixed_broker_runs_a_brokered_static_read_tool_through_ordinary_tool_authorization() {
    let fixture = fixture(Vec::new()).await;
    let static_id = AiToolId::parse("records.read").expect("static tool ID");
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&static_id)
        .expect("fixture should register the static read tool")
        .clone();
    let semantics = GraphqlSemanticCatalog::compose(
        Vec::new(),
        &GraphqlOperationCatalog::compose(std::iter::empty()),
    )
    .expect("empty semantic catalogue should validate");
    let capability_index = Arc::new(
        AiCapabilityIndex::compile(
            GraphqlExecutionTargetId::parse("local-application")
                .expect("static target should validate"),
            crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
            &semantics,
            None,
            None,
            None,
            [descriptor.clone()],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .expect("static capability index should compile"),
    );
    let broker = Arc::new(
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(BrokerCurrentIndex(Arc::clone(&capability_index))),
            Arc::new(BrokerAuthority {
                allowed: AtomicBool::new(true),
                policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
            }),
            Arc::new(SystemClock),
            Duration::seconds(30),
        )
        .expect("capability broker should validate"),
    );
    let capability_index_set = AiCapabilityIndexSet::compile([Arc::clone(&capability_index)])
        .expect("capability index set should compile");
    let capabilities = ProviderCapabilities {
        custom_tools: true,
        capability_delivery_modes: BTreeSet::from([AiCapabilityDeliveryMode::FixedBroker]),
        ..ProviderCapabilities::default()
    };
    // The static tool is not a bootstrap definition: the surface is the
    // four broker definitions only, and the session binding is the one a
    // run with no static tool at all would have.
    let select = |session: AiCapabilityBrokerSession| {
        AiCapabilityDeliveryTurn::select(
            &capabilities,
            capability_index_set.fingerprint(),
            Vec::new(),
            true,
            AiProviderCapabilitySessionBinding::new(
                AiCapabilityDeliveryMode::FixedBroker,
                capability_index_set.fingerprint(),
                BTreeSet::new(),
                "test-provider-projection-v1",
                "coordinator-test-model",
                ModelReasoningEffort::Unspecified,
                "f".repeat(64),
            )
            .expect("provider capability binding should validate"),
            Arc::clone(&broker),
            session,
        )
        .expect("fixed broker delivery should select")
    };
    let unbrokered = select(
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .expect("broker session should validate"),
    );
    let delivery = select(
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .expect("broker session should validate")
            .with_brokered_static_tools(BTreeSet::from([descriptor.fingerprint.clone()]))
            .expect("brokered static tools should validate"),
    );
    assert_eq!(delivery.current_tools(), unbrokered.current_tools());
    assert_eq!(delivery.current_tools().len(), 5);
    assert_eq!(
        delivery.session_binding().fingerprint(),
        unbrokered.session_binding().fingerprint()
    );

    // Hierarchical rules apply to a brokered static tool exactly as they
    // apply to an offered one.
    let rules = test_rules(fixture.scope.clone());
    assert!(crate::orm_coordinator::brokered_static_tools_follow_rules(
        &delivery, &rules
    ));
    let restricted = AiResolvedRuleSet::new(
        fixture.scope.clone(),
        AiRuleConstraints {
            allowed_tool_fingerprints: Some(
                delivery
                    .current_tools()
                    .iter()
                    .map(|definition| definition.fingerprint.clone())
                    .collect(),
            ),
            ..rules.constraints().clone()
        },
        rules.applied_layers().to_vec(),
    )
    .expect("restricted rules should validate");
    assert!(!crate::orm_coordinator::brokered_static_tools_follow_rules(
        &delivery,
        &restricted
    ));
    assert!(crate::orm_coordinator::brokered_static_tools_follow_rules(
        &unbrokered,
        &restricted
    ));

    let definitions = delivery.current_tools();
    let definition = |tool_id: &str| {
        definitions
            .iter()
            .find(|definition| definition.tool_id == tool_id)
            .expect("fixed broker should offer the operation")
    };
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_capability_broker_result",
        "none",
        "egress-v1",
    )
    .expect("broker result route should validate");
    let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(TestRuleResolver::default()),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
            .expect("checkpoint limits should validate"),
    );
    let tool_service = OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            16_384,
            256 * 1_024,
            8,
            8,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("tool limits should validate"),
    );
    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(8, 8).expect("broker loop limits should validate"),
    );
    let broker_turns = BrokerTurnTestHarness {
        fixture: &fixture,
        checkpoint_service: &checkpoint_service,
        tool_service: &tool_service,
        route: &route,
        delivery: &delivery,
    };

    let discover = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &fixture.lease,
            None,
            "static-broker-response-1",
            "static-broker-discover-call",
            definition(AI_CAPABILITY_DISCOVER_TOOL_ID),
            json!({
                "text": "read one authorized record",
                "namespace": null,
                "kind": null,
                "entityOrClass": null,
                "maximumResults": 4
            }),
        ),
    )
    .await;
    let (discover_call, lease) = broker_turns
        .persist_and_execute(&mut guard, &fixture.lease, &discover, &[&discover])
        .await;
    let candidate = &broker_output(&discover_call)["candidates"][0];
    assert_eq!(candidate["capabilityId"], "records.read");
    assert_eq!(candidate["kind"], "reviewed_static");

    let describe = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &lease,
            Some("static-broker-response-1".to_owned()),
            "static-broker-response-2",
            "static-broker-describe-call",
            definition(AI_CAPABILITY_DESCRIBE_TOOL_ID),
            json!({
                "capabilityId": candidate["capabilityId"],
                "candidateReference": candidate["candidateReference"]
            }),
        ),
    )
    .await;
    let (describe_call, lease) = broker_turns
        .persist_and_execute(&mut guard, &lease, &describe, &[&discover, &describe])
        .await;
    let description = broker_output(&describe_call);
    // Describe carries the review metadata and a signature of the
    // reviewed argument schema of the exact registered tool, whose
    // result is fixed.
    assert_eq!(description["kind"], "reviewed_static");
    assert_eq!(description["risk"], json!(descriptor.risk));
    assert_eq!(description["approval"], json!(descriptor.approval));
    assert_eq!(description["version"], 3);
    let operations = description["operations"].as_array().expect("operations");
    assert_eq!(operations.len(), 1);
    let signature = operations[0]["signature"].as_str().expect("signature");
    assert!(signature.ends_with("-> fixed"), "{signature}");
    assert!(description.get("planSchema").is_none());
    let loaded_reference = description["loadedReference"]
        .as_str()
        .expect("description should carry an opaque loaded reference")
        .to_owned();

    // Arguments the registered schema refuses never reach the resolver.
    let invalid = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &lease,
            Some("static-broker-response-2".to_owned()),
            "static-broker-response-invalid",
            "static-broker-invalid-call",
            definition(AI_CAPABILITY_EXECUTE_TOOL_ID),
            json!({
                "loadedReference": loaded_reference,
                "arguments": [{"name": "unreviewed", "value": "record-7"}],
                "selections": []
            }),
        ),
    )
    .await;
    let (invalid_call, lease) = broker_turns
        .persist_and_execute(
            &mut guard,
            &lease,
            &invalid,
            &[&discover, &describe, &invalid],
        )
        .await;
    assert_eq!(broker_output(&invalid_call)["code"], "invalid_arguments");
    assert_eq!(
        invalid_call.state(),
        AiApplicationToolCallState::ExecutionFailed
    );

    let execute = commit_broker_provider_budget(
        &fixture,
        broker_provider_result(
            &lease,
            Some("static-broker-response-invalid".to_owned()),
            "static-broker-response-3",
            "static-broker-execute-call",
            definition(AI_CAPABILITY_EXECUTE_TOOL_ID),
            json!({
                "loadedReference": loaded_reference,
                "arguments": [{"name": "recordId", "value": "record-7"}],
                "selections": []
            }),
        ),
    )
    .await;
    let (execute_call, _lease) = broker_turns
        .persist_and_execute(
            &mut guard,
            &lease,
            &execute,
            &[&discover, &describe, &invalid, &execute],
        )
        .await;
    assert_eq!(execute_call.state(), AiApplicationToolCallState::Completed);
    assert!(
        broker_output(&execute_call)
            .to_string()
            .contains("record-7"),
        "unexpected brokered static output: {}",
        broker_output(&execute_call)
    );

    let rows = AiToolCallRecord::query(fixture.database.pool())
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(fixture.lease.run_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(10)
        .fetch_all()
        .await
        .expect("broker tool rows should load");
    // Every row is a broker call; the static tool never became a
    // provider definition.
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| {
        [
            AI_CAPABILITY_DISCOVER_TOOL_ID,
            AI_CAPABILITY_DESCRIBE_TOOL_ID,
            AI_CAPABILITY_EXECUTE_TOOL_ID,
        ]
        .contains(&row.tool_id.as_str())
    }));
    let executed = rows
        .iter()
        .find(|row| row.state == "completed" && row.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
        .expect("completed brokered static row");
    // The stored result is bound to the static tool's own reviewed
    // disclosure schema.
    assert_eq!(
        executed.disclosure_schema_fingerprint.as_deref(),
        fixture
            .runtime
            .tool_catalog()
            .disclosure_schema(&static_id)
            .map(crate::AiDisclosureSchema::fingerprint)
    );
}

#[tokio::test]
async fn mixed_static_and_generated_reads_execute_through_one_fresh_principal_path() {
    let (_, generated_catalog) = generated_query_catalog();
    let generated_id = generated_catalog
        .capabilities()
        .next()
        .expect("one generated query should compile")
        .id()
        .as_str()
        .to_owned();
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("mixed-read-response".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "static-call".to_owned(),
            tool_id: "records.read".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "static-call".to_owned(),
            arguments: json!({"recordId": "static-1"}),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "generated-call".to_owned(),
            tool_id: generated_id,
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "generated-call".to_owned(),
            arguments: json!({
                "arguments": {"recordId": "generated-1"},
                "selections": ["recordId", "subject"],
                "relationshipArguments": {},
                "relationshipMaximumItems": {}
            }),
        },
        ProviderEvent::Usage {
            input_tokens: 18,
            output_tokens: 7,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("mixed-read-response".to_owned()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    let provider_result = executor
        .execute(&fixture.lease, mixed_read_plan(&fixture))
        .await
        .expect("one mixed provider turn should validate");
    assert_eq!(provider_result.tool_calls().len(), 2);

    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_mixed_read_results",
        "none",
        "egress-v1",
    )
    .expect("test mixed result route should validate");
    let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(TestRuleResolver::default()),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
            .expect("checkpoint limits should validate"),
    );
    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
    );
    guard
        .observe_provider_turn(&provider_result)
        .expect("mixed provider turn should bind to the loop guard");
    let (rules, usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
    let mut current_lease = checkpoint_service
        .persist_provider_turn(
            &fixture.lease,
            &provider_result,
            &fixture.scope,
            "mixed-read-test",
            &route,
            &rules,
            usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("mixed provider result should checkpoint");
    let resolutions_before = fixture.principal_resolutions.load(Ordering::SeqCst);
    let service = OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
        AiApplicationToolCallLimits::new(
            8_192,
            16_384,
            4,
            4,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("test tool limits should validate"),
    );
    let mut persisted = Vec::new();
    for tool_call_index in 0..2 {
        let context = AiApplicationToolCallContext::new(
            0,
            tool_call_index,
            fixture.scope.clone(),
            "mixed-read-test",
            "mixed-read-response",
        )
        .expect("mixed tool context should validate");
        let call = service
            .execute_read_only(&current_lease, &provider_result, context, route.clone())
            .await
            .expect("each mixed read should use the ordinary durable service");
        current_lease = call.lease().clone();
        persisted.push(call);
    }
    assert!(persisted.iter().all(|call| {
        call.state() == AiApplicationToolCallState::Completed && call.model_input().is_some()
    }));
    assert_eq!(
        persisted
            .iter()
            .map(AiPersistedApplicationToolCall::provider_call_id)
            .collect::<Vec<_>>(),
        vec!["static-call", "generated-call"]
    );
    assert!(
        fixture.principal_resolutions.load(Ordering::SeqCst) >= resolutions_before + 4,
        "each invocation must rehydrate before and after ordinary resolver execution"
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
}

#[test]
fn extended_tool_limits_are_admitted_by_stream_and_durable_executor() {
    for limit in [256, 1_024] {
        assert!(
            AiProviderCallLimits::new(4_096, 65_536, 8_388_608)
                .unwrap()
                .with_maximum_tool_calls(limit)
                .is_ok()
        );
        assert!(
            crate::AiApplicationToolCallLimits::new(
                65_536,
                16_777_216,
                256,
                limit,
                Duration::seconds(60),
                Duration::seconds(60)
            )
            .is_ok()
        );
    }
    assert!(
        AiProviderCallLimits::new(1, 1, 1)
            .unwrap()
            .with_maximum_tool_calls(1_025)
            .is_err()
    );
    assert!(
        crate::AiApplicationToolCallLimits::new(
            1,
            1,
            256,
            1_025,
            Duration::seconds(1),
            Duration::seconds(1)
        )
        .is_err()
    );
}
