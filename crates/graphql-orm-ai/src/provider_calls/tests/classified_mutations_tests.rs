use super::*;

#[tokio::test]
async fn claim_heartbeat_wait_keeps_inline_turn_polled_and_holds_the_fence() {
    let fixture = fixture(Vec::new()).await;
    let lease = Arc::new(Mutex::new(fixture.lease.clone()));
    let inline_lease = lease.clone();
    let turn = async move {
        let guard = inline_lease.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(guard);
        std::future::pending::<()>().await;
    };
    tokio::pin!(turn);
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::select! {
            () = &mut turn => panic!("provider must still be active at renewal"),
            guard = lease_after_delay(&lease, std::time::Duration::from_millis(1)) => {
                assert_eq!(guard.run_id(), fixture.lease.run_id());
                assert!(lease.try_lock().is_err(), "renewal must retain the fence");
            }
        }
    })
    .await
    .expect("claim heartbeat must keep polling the inline lease owner");
    assert!(lease.try_lock().is_ok());
}

#[tokio::test]
async fn live_flush_keeps_inline_lease_owner_polled_and_drops_waiter_on_completion() {
    let fixture = fixture(Vec::new()).await;
    let lease = Arc::new(Mutex::new(fixture.lease.clone()));
    let inline_lease = lease.clone();
    let mut stream: crate::ProviderEventStream = Box::pin(async_stream::stream! {
        let guard = inline_lease.lock().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        drop(guard);
        yield Ok(ProviderEvent::ResponseCompleted { response_id: None });
    });
    let poll = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            match next_live_provider_event(&mut stream, &lease, std::time::Duration::from_millis(1))
                .await
            {
                LiveProviderPoll::Event(event) => break event,
                LiveProviderPoll::Flush(_) => {}
            }
        }
    })
    .await
    .expect("flush timer must keep polling its inline lease owner");
    assert!(matches!(
        poll,
        Some(Ok(ProviderEvent::ResponseCompleted { .. }))
    ));
    assert!(
        lease.try_lock().is_ok(),
        "losing maintenance waiter must be dropped"
    );
    // Once the provider is idle, maintenance must still run normally.
    let mut pending: crate::ProviderEventStream = Box::pin(futures::stream::pending());
    assert!(matches!(
        next_live_provider_event(&mut pending, &lease, std::time::Duration::from_millis(1)).await,
        LiveProviderPoll::Flush(_)
    ));
}

#[tokio::test]
async fn classified_static_plan_is_explicit_and_keeps_read_only_defaults() {
    let fixture = static_automatic_fixture().await;
    let mut definitions = mixed_read_definitions(&fixture);
    let mut policy = static_read_policy(&fixture);
    let mut write_policy = AiToolPolicySet::new(ToolMaturity::AutonomousWrite);
    for id in ["records.read", "records.automatic", "records.update"] {
        let descriptor = fixture
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse(id).unwrap())
            .unwrap();
        write_policy.bind(AiToolPolicyBinding {
            tool_id: descriptor.id.clone(),
            fingerprint: descriptor.fingerprint.clone(),
            enabled: true,
        });
        if id != "records.read" {
            definitions.push(ModelToolDefinition {
                tool_id: id.to_owned(),
                provider_name: id.replace('.', "_"),
                fingerprint: descriptor.fingerprint.clone(),
                description: descriptor.description.clone(),
                parameters: descriptor.argument_schema.clone(),
                strict: true,
                defer_loading: false,
            });
        }
    }
    let build = |definitions: Vec<ModelToolDefinition>, selected_policy: &AiToolPolicySet| {
        let mut base = plan(&fixture);
        base.request.tools = definitions;
        base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
        AiProviderCallPlan::new_with_classified_tools(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            base.correlation_id,
            fixture.runtime.tool_catalog(),
            selected_policy,
            &fixture.generated_target_policy,
        )
    };
    let admitted = build(definitions.clone(), &write_policy).unwrap();
    assert!(admitted.has_classified_application_tools());
    assert!(admitted.allows_native_control());
    assert!(!tool_plan(&fixture).allows_native_control());
    assert!(admitted.allows_native_control());
    assert!(admitted.clone().allows_native_control());
    assert!(!plan(&fixture).allows_native_control());
    let ordinary_read = read_capability_plan_with(
        &fixture,
        mixed_read_definitions(&fixture),
        &static_read_policy(&fixture),
        &fixture.generated_target_policy,
    )
    .unwrap();
    assert!(!ordinary_read.allows_native_control());
    assert!(!admitted.has_only_classified_mutations());
    assert_eq!(admitted.tool_rule_bindings.len(), 4);
    assert!(build(definitions.clone(), &policy).is_err());
    assert!(
        read_capability_plan_with(
            &fixture,
            definitions.clone(),
            &write_policy,
            &fixture.generated_target_policy
        )
        .is_err()
    );
    for change in 0..4 {
        let mut altered = definitions.clone();
        match change {
            0 => altered[2].fingerprint = "0".repeat(64),
            1 => altered[2].parameters = json!({"type":"object"}),
            2 => altered[2].tool_id = "unknown.tool".to_owned(),
            _ => altered[2].strict = false,
        }
        assert!(build(altered, &write_policy).is_err());
    }
    // Even a present entry remains disabled under an explicit policy snapshot.
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.automatic").unwrap())
        .unwrap();
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: false,
    });
    assert!(build(definitions, &policy).is_err());
}

#[tokio::test]
async fn classified_static_escalated_approval_rechecks_exact_policy_before_effect() {
    let events = vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("escalated-response".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "escalated-call".to_owned(),
            tool_id: "records.automatic".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "escalated-call".to_owned(),
            arguments: json!({"recordId":"review"}),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("escalated-response".to_owned()),
        },
    ];
    let fixture = fixture_with_optional_provider_and_automatic_static(
        MockProvider::new(events),
        Arc::new(AllowAccess),
        true,
        None,
        true,
    )
    .await;
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.automatic").unwrap())
        .unwrap();
    let mut policy = AiToolPolicySet::new(ToolMaturity::AutonomousWrite);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let mut base = plan(&fixture);
    base.request.tools = vec![ModelToolDefinition {
        tool_id: descriptor.id.as_str().to_owned(),
        provider_name: "records_automatic".to_owned(),
        fingerprint: descriptor.fingerprint.clone(),
        description: descriptor.description.clone(),
        parameters: descriptor.argument_schema.clone(),
        strict: true,
        defer_loading: false,
    }];
    base.transfers[0].estimated_bytes = base.request.conservative_egress_bytes();
    let plan = AiProviderCallPlan::new_with_classified_tools(
        base.provider_kind,
        base.request,
        base.budget,
        base.transfers,
        base.correlation_id,
        fixture.runtime.tool_catalog(),
        &policy,
        &fixture.generated_target_policy,
    )
    .unwrap();
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let result = executor.execute(&fixture.lease, plan).await.unwrap();
    let (service, approvals) = consequential_test_service(&fixture);
    // Native ephemeral providers cannot leave a human wait with a running lease.
    assert!(
        service
            .prepare_native_approval(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture)
            )
            .await
            .is_err()
    );
    let requested = service
        .request_approval(
            &fixture.lease,
            &result,
            automatic_mutation_context(&fixture),
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .unwrap();
    let row = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .unwrap()
        .unwrap();
    approvals
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: row.id,
                decision: AiApprovalDecision::Approve,
                expected_version: row.row_version,
            },
        )
        .await
        .unwrap();
    fixture.tool_policy_version.store(2, Ordering::SeqCst);
    assert!(
        service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                automatic_mutation_route()
            )
            .await
            .is_err()
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
    fixture.tool_policy_version.store(1, Ordering::SeqCst);
    let outcome = service
        .execute_approved(
            requested.lease(),
            requested.approval_id(),
            requested.tool_call_id(),
            automatic_mutation_route(),
        )
        .await
        .unwrap();
    assert!(outcome.persisted().is_some());
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    assert!(
        service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                automatic_mutation_route()
            )
            .await
            .is_err()
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn direct_approval_required_generated_mutation_executes_once_after_approval() {
    let fixture = fixture_with_optional_provider_and_automatic_static_with_start(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        Some(AiMutationExecutionPolicy::ApprovalRequired),
        None,
        false,
        true,
    )
    .await;
    let result = commit_broker_provider_budget(&fixture, automatic_mutation_result(&fixture)).await;
    let (service, approvals) = consequential_test_service(&fixture);
    let requested = service
        .request_approval(
            &fixture.lease,
            &result,
            automatic_mutation_context(&fixture),
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .expect("direct approval request");
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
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
        .expect("approve");
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
    let outcome = service
        .execute_approved(
            requested.lease(),
            requested.approval_id(),
            requested.tool_call_id(),
            automatic_mutation_route(),
        )
        .await
        .expect("approved execution");
    assert!(
        outcome
            .persisted()
            .is_some_and(|call| call.state() == AiApplicationToolCallState::Completed),
        "approved generated mutation did not complete: {outcome:?}"
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    assert!(
        service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                automatic_mutation_route(),
            )
            .await
            .is_err()
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn classified_static_automatic_lifecycle_retains_trusted_origin_and_does_not_replay() {
    let fixture = static_automatic_fixture().await;
    let result = static_automatic_result(&fixture, "54");
    let service = automatic_mutation_service(&fixture, fixture.audit.clone());
    assert_eq!(
        service
            .classify_tool_call(
                &fixture.lease,
                &result,
                &automatic_mutation_context(&fixture)
            )
            .await
            .unwrap(),
        crate::AiApplicationToolDisposition::AutomaticMutation
    );
    let outcome = service
        .execute_automatic_mutation(
            &fixture.lease,
            &result,
            automatic_mutation_context(&fixture),
            automatic_mutation_route(),
        )
        .await
        .unwrap();
    assert!(outcome.persisted().is_some());
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    let call = AiToolCallRecord::find_by_id(&fixture.database, &outcome.tool_call_id().0)
        .await
        .unwrap()
        .unwrap();
    let origin: crate::AiToolExecutionProvenance =
        serde_json::from_value(call.execution_provenance.unwrap()).unwrap();
    assert_eq!(origin.session_id(), fixture.lease.session_id());
    assert_eq!(origin.run_id(), fixture.lease.run_id());
    assert_eq!(origin.provider_call_id(), "static-mutation-call");
    assert_eq!(origin.argument_hash(), call.argument_hash);
    assert!(origin.approval_id().is_none());
    assert!(!serde_json::to_string(&origin).unwrap().contains("recordId"));
    assert!(
        service
            .execute_automatic_mutation(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                automatic_mutation_route()
            )
            .await
            .is_err()
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn classified_static_policy_escalation_refuses_automatic_effect_before_checkpoint() {
    let fixture = static_automatic_fixture().await;
    let result = static_automatic_result(&fixture, "review");
    let service = automatic_mutation_service(&fixture, fixture.audit.clone());
    assert_eq!(
        service
            .classify_tool_call(
                &fixture.lease,
                &result,
                &automatic_mutation_context(&fixture)
            )
            .await
            .unwrap(),
        crate::AiApplicationToolDisposition::ApprovalRequired
    );
    assert!(
        service
            .execute_automatic_mutation(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                automatic_mutation_route()
            )
            .await
            .is_err()
    );
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
    assert!(
        AiToolCallRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap()
            .is_empty()
    );
    let mut changed = result.clone();
    changed.tool_calls[0].arguments = json!({"recordId": "54", "unregistered": true});
    assert!(
        service
            .classify_tool_call(
                &fixture.lease,
                &changed,
                &automatic_mutation_context(&fixture)
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn automatic_mutation_post_effect_faults_converge_without_replay() {
    for fault in [
        AutomaticMutationTestFault::AfterResolver,
        AutomaticMutationTestFault::SerializeResult,
        AutomaticMutationTestFault::BoundResult,
        AutomaticMutationTestFault::ReauthorizeResult,
        AutomaticMutationTestFault::ProtectResult,
        AutomaticMutationTestFault::FinishResult,
    ] {
        let fixture = automatic_mutation_fixture().await;
        let result = automatic_mutation_result(&fixture);
        let service = automatic_mutation_service(&fixture, fixture.audit.clone())
            .with_automatic_mutation_fault(fault);
        let outcome = service
            .execute_automatic_mutation(
                &fixture.lease,
                &result,
                automatic_mutation_context(&fixture),
                automatic_mutation_route(),
            )
            .await
            .expect("post-effect failure should durably converge");
        assert!(matches!(
            outcome,
            AiConsequentialToolCallOutcome::RecoveryRequired { .. }
        ));
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should remain auditable");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            run.error_code.as_deref(),
            Some("automatic_mutation_uncertain")
        );
        let calls = AiToolCallRecord::query(fixture.database.pool())
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(fixture.lease.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(2)
            .fetch_all()
            .await
            .expect("automatic call checkpoint should be queryable");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].state, "executing");
        assert!(
            service
                .execute_automatic_mutation(
                    &fixture.lease,
                    &result,
                    automatic_mutation_context(&fixture),
                    automatic_mutation_route(),
                )
                .await
                .is_err(),
            "terminal recovery must fence replay"
        );
        assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn automatic_mutation_egress_audit_failure_is_exactly_persisted() {
    let fixture = automatic_mutation_fixture().await;
    let result = automatic_mutation_result(&fixture);
    let service = automatic_mutation_service(&fixture, Arc::new(FailAudit));
    let outcome = service
        .execute_automatic_mutation(
            &fixture.lease,
            &result,
            automatic_mutation_context(&fixture),
            automatic_mutation_route(),
        )
        .await
        .expect("known resolver success and audit failure should persist");
    let persisted = outcome
        .persisted()
        .expect("audit failure is a known durable result");
    assert_eq!(
        persisted.state(),
        AiApplicationToolCallState::EgressAuditFailed
    );
    assert!(persisted.model_input().is_none());
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 1);
    let call = AiToolCallRecord::find_by_id(&fixture.database, &persisted.id().0)
        .await
        .expect("tool call lookup should succeed")
        .expect("tool call should remain auditable");
    assert_eq!(call.state, "egress_audit_failed");
    assert!(call.protected_result.is_some());
    assert!(call.completed_at.is_some());
}

#[tokio::test]
async fn one_custom_tool_definition_still_requires_parallel_rule_capability() {
    let fixture = fixture(Vec::new()).await;
    let plan = tool_plan(&fixture);
    assert_eq!(plan.request.tools.len(), 1);

    let mut constraints = test_rules(fixture.scope.clone()).constraints().clone();
    constraints.allowed_provider_capabilities = Some(BTreeSet::from([
        AiRuleProviderCapability::Streaming,
        AiRuleProviderCapability::CustomTools,
    ]));
    let without_parallel = AiAgentRuleResolution::new(
        AiResolvedRuleSet::new(fixture.scope.clone(), constraints.clone(), Vec::new())
            .expect("test rules should validate"),
        OffsetDateTime::now_utc(),
    )
    .expect("test rule resolution should validate");
    assert!(matches!(
        plan.project_rule_usage(&without_parallel, AiRuleRunUsage::default(), false),
        Err(AiError::EgressDenied)
    ));

    constraints
        .allowed_provider_capabilities
        .as_mut()
        .expect("test allowlist should exist")
        .insert(AiRuleProviderCapability::ParallelToolCalls);
    let with_parallel = AiAgentRuleResolution::new(
        AiResolvedRuleSet::new(fixture.scope, constraints, Vec::new())
            .expect("test rules should validate"),
        OffsetDateTime::now_utc(),
    )
    .expect("test rule resolution should validate");
    plan.project_rule_usage(&with_parallel, AiRuleRunUsage::default(), false)
        .expect("both custom-tool capabilities should permit the estimate");
}

#[tokio::test]
async fn retained_dynamic_tools_and_governed_web_search_share_one_plan() {
    let fixture = fixture(Vec::new()).await;
    let plan = dynamic_web_search_plan(&fixture, 2);
    let resolution =
        AiAgentRuleResolution::new(test_rules(fixture.scope.clone()), OffsetDateTime::now_utc())
            .expect("test rules should resolve");
    plan.project_rule_usage(&resolution, AiRuleRunUsage::default(), false)
        .expect("the combined tool and hosted-search estimate should fit current rules");

    crate::AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
        plan,
        crate::AiToolResultEgressRoute::new(
            "mock-profile",
            "local-mock",
            AiDestinationTrust::ManagedProvider,
            "test_inference",
            "none",
            "egress-v1",
        )
        .expect("test result-egress route should validate"),
        resolution.rules().clone(),
        false,
    )
    .expect("governed hosted search should coexist with retained dynamic tools");
}

#[tokio::test]
async fn compaction_readmits_the_model_and_rejects_a_replacement_adapter_before_dispatch() {
    for (profile, admitted, dispatched) in [
        ("mock-profile", false, false),
        ("retired-profile", true, false),
        ("mock-profile", true, true),
    ] {
        check_compaction_dispatch(profile, admitted, false, false, dispatched).await;
    }
}

#[tokio::test]
async fn compaction_refuses_a_same_profile_replacement_adapter() {
    check_compaction_dispatch("mock-profile", true, true, false, false).await;
}

#[tokio::test]
async fn compaction_refuses_a_lease_that_expires_during_host_admission() {
    check_compaction_dispatch("mock-profile", true, false, true, false).await;
}

async fn check_compaction_dispatch(
    profile: &str,
    admitted: bool,
    replaces_adapter: bool,
    expires_during_admission: bool,
    dispatched: bool,
) {
    use crate::{AiProvider as _, ModelReasoningEffort, ModelReasoningEffortProfile};
    let mock = MockProvider::new(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("summary".into()),
        },
        ProviderEvent::TextDelta {
            text: "summary".into(),
        },
        ProviderEvent::Usage {
            input_tokens: 10,
            output_tokens: 3,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("summary".into()),
        },
    ]);
    let capabilities = mock.capabilities();
    let mock = mock.with_capabilities(crate::ProviderCapabilities {
        reasoning_effort_profiles: vec![
            ModelReasoningEffortProfile::new(
                "mock-model",
                [ModelReasoningEffort::Low],
                ModelReasoningEffort::Low,
            )
            .unwrap(),
        ],
        ..capabilities
    });
    let fixture = fixture_with_provider(mock).await;
    let mut plan = plan(&fixture);
    plan.request.reasoning_effort = ModelReasoningEffort::Low;
    plan.budget.reasoning_effort = ModelReasoningEffort::Low;
    plan.transfers[0].provider_profile_id = profile.to_owned();
    plan.transfers[0].purpose = crate::provider::CONTEXT_COMPACTION_PURPOSE.to_owned();
    let selection = crate::AiSessionExecutionSelection::new(
        plan.provider_kind.clone(),
        profile,
        plan.request.model.as_str(),
        ModelReasoningEffort::Low,
    )
    .unwrap();
    let encoded = selection.encode().unwrap();
    AiSessionRecord::update_by_id(
        &fixture.database,
        &fixture.lease.session_id().0,
        crate::persistence::UpdateAiSessionRecordInput {
            execution_selection: Some(Some(encoded.clone())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiRunRecord::update_by_id(
        &fixture.database,
        &fixture.lease.run_id().0,
        crate::persistence::UpdateAiRunRecordInput {
            execution_selection: Some(Some(encoded)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    let lease = crate::orm_runs::lease_from_record(&run).unwrap();
    let plan = AiProviderCallPlan::new(
        plan.provider_kind,
        plan.request,
        plan.budget,
        plan.transfers,
        plan.correlation_id,
    )
    .expect("pinned compaction plan should validate");
    // Change host admission after constructing the request and before dispatch.
    fixture
        .compaction_admission
        .admitted
        .store(admitted, Ordering::SeqCst);
    if replaces_adapter {
        // Both routes have the same kind, profile, and model. The
        // registered adapter is a different instance from the approved one.
        *fixture.compaction_admission.provider.lock().unwrap() =
            Arc::new(MockProvider::new(vec![]).with_capabilities(fixture.mock.capabilities()));
    }
    let clock = FixedClock::new(OffsetDateTime::now_utc());
    if expires_during_admission {
        *fixture
            .compaction_admission
            .expire_during_admission
            .lock()
            .unwrap() = Some(clock.clone());
    }
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(clock.clone()),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    )
    .with_context_compaction_selection_reader(Arc::new(CompactionSelectionReader {
        selection,
        durable: crate::OrmAiRunExecutionSelectionReader::new(
            fixture.database.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(clock),
        ),
    }));
    let result = executor.execute(&lease, plan).await;
    if dispatched {
        result.expect("the admitted profile and model should dispatch");
    } else {
        assert!(matches!(result, Err(AiError::PreTransportProviderFailed)));
    }
    assert_eq!(fixture.mock.request_count(), u64::from(dispatched));
}
