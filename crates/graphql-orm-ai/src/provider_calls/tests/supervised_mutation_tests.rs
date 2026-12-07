use super::*;

#[tokio::test]
async fn supervised_mutation_requires_preview_approval_and_fresh_resolver_authorization() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("supervised-response-1".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "supervised-call-1".to_owned(),
            tool_id: "records.update".to_owned(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "supervised-call-1".to_owned(),
            delta: "{\"recordId\":\"54\"}".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "supervised-call-1".to_owned(),
            arguments: json!({"recordId": "54"}),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("supervised-response-1".to_owned()),
        },
    ])
    .await;
    let provider_executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    let provider_plan = supervised_tool_plan(&fixture);
    let rule_resolution =
        AiAgentRuleResolution::new(test_rules(fixture.scope.clone()), OffsetDateTime::now_utc())
            .expect("supervised rules should resolve");
    assert!(matches!(
        plan(&fixture).project_supervised_rule_usage(
            &rule_resolution,
            AiRuleRunUsage::default(),
            false,
        ),
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        provider_plan.project_rule_usage(&rule_resolution, AiRuleRunUsage::default(), false,),
        Err(AiError::Forbidden)
    ));
    provider_plan
        .project_supervised_rule_usage(&rule_resolution, AiRuleRunUsage::default(), false)
        .expect("supervised plan should fit exact current rules");
    let provider_result = provider_executor
        .execute(&fixture.lease, provider_plan)
        .await
        .expect("supervised provider call should normalize");
    let approval_service = OrmAiApprovalService::new(
        fixture.database.clone(),
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowApprovals),
        Arc::new(fixture.runtime.tool_catalog().clone()),
        agql_auth::RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: Vec::new(),
            allowed_acr: Vec::new(),
            required_amr: Vec::new(),
            required_context: None,
            match_mode: agql_auth::AssuranceMatchMode::All,
        },
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(SystemClock),
    );
    let service = OrmAiConsequentialToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        approval_service.clone(),
        Arc::new(PreviewBuilder),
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
    let context = AiApplicationToolCallContext::new(
        0,
        0,
        fixture.scope.clone(),
        "supervised-tool-test",
        provider_result.budget_reservation_id().0.to_string(),
    )
    .expect("supervised context should validate");
    let supervised_descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
        .expect("supervised descriptor should exist");
    let supervised_contract = supervised_descriptor
        .graphql_contract
        .clone()
        .expect("supervised descriptor should bind GraphQL");
    let direct_request = ToolGraphqlRequest {
        document: supervised_descriptor.document.clone(),
        operation_name: supervised_contract.operation_name.clone(),
        contract: supervised_contract,
        variables: json!({"recordId": "54"}),
        invocation: GraphqlInvocationContext {
            run_id: fixture.lease.run_id(),
            tool_call_id: AiToolCallId::new(),
            scope: fixture.scope.clone(),
            correlation_id: "approval-bypass-test".to_owned(),
            causation_id: "approval-bypass-test".to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        },
    };
    assert!(matches!(
        fixture
            .runtime
            .execute_tool(
                fixture.lease.principal_reference(),
                &supervised_descriptor.id,
                direct_request,
            )
            .await,
        Err(AiError::Forbidden)
    ));
    let requested = service
        .request_approval(
            &fixture.lease,
            &provider_result,
            context,
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .expect("supervised call should park for approval");
    let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    assert_eq!(pending.state, "pending");
    assert!(
        AiSessionEventRecord::query(fixture.database.pool())
            .filter(AiSessionEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(fixture.lease.session_id().0),
                    ..Default::default()
                }),
                event_type: Some(graphql_orm::graphql::filters::StringFilter {
                    eq: Some("application_tool_started".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(1)
            .fetch_all()
            .await
            .expect("staged tool lifecycle should be queryable")
            .is_empty(),
        "approval staging must not claim that execution started"
    );
    let decided = approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: requested.approval_id().0,
                decision: AiApprovalDecision::Approve,
                expected_version: pending.row_version,
            },
        )
        .await
        .expect("human approval should persist");
    assert_eq!(decided.state, "approved");
    fixture.tool_policy_version.store(2, Ordering::SeqCst);
    let stale_policy_route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_supervised_tool_result",
        "none",
        "egress-v1",
    )
    .expect("stale-policy route should validate");
    assert!(matches!(
        service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                stale_policy_route,
            )
            .await,
        Err(AiError::Forbidden)
    ));
    let still_approved =
        AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should remain present");
    assert_eq!(still_approved.state, "approved");
    fixture.tool_policy_version.store(1, Ordering::SeqCst);
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_supervised_tool_result",
        "none",
        "egress-v1",
    )
    .expect("supervised result route should validate");
    let outcome = service
        .execute_approved(
            requested.lease(),
            requested.approval_id(),
            requested.tool_call_id(),
            route,
        )
        .await
        .expect("approved mutation should execute and persist");
    let persisted = outcome
        .persisted()
        .expect("unambiguous resolver result should persist");
    assert_eq!(persisted.state(), AiApplicationToolCallState::Completed);
    assert!(persisted.model_input().is_some());
    let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
        .await
        .expect("tool call lookup should succeed")
        .expect("tool call should exist");
    assert_eq!(call.state, "completed");
    assert_eq!(
        call.authorization_policy_version.as_deref(),
        Some("tool-policy-v1")
    );
    assert_eq!(
        call.provider_kind.as_deref(),
        Some(ProviderKind::OpenAiCompatible.as_str())
    );
    assert_eq!(call.provider_model.as_deref(), Some("mock-model"));
    assert_eq!(call.correlation_id.as_deref(), Some("supervised-tool-test"));
    let lifecycle_events = AiSessionEventRecord::query(fixture.database.pool())
        .filter(AiSessionEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(fixture.lease.session_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(100)
        .fetch_all()
        .await
        .expect("supervised lifecycle should load");
    let started = lifecycle_events
        .iter()
        .filter(|event| event.event_type == "application_tool_started")
        .collect::<Vec<_>>();
    let completed = lifecycle_events
        .iter()
        .filter(|event| event.event_type == "application_tool_completed")
        .collect::<Vec<_>>();
    assert_eq!(started.len(), 1);
    assert_eq!(completed.len(), 1);
    assert!(started[0].sequence < completed[0].sequence);
    let consumed = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should remain auditable");
    assert_eq!(consumed.state, "consumed");
    assert_eq!(consumed.consumed_uses, 1);
    let replay_route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_supervised_tool_result",
        "none",
        "egress-v1",
    )
    .expect("replay route should validate");
    assert!(matches!(
        service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                replay_route,
            )
            .await,
        Err(AiError::Conflict)
    ));

    fixture
        .run_service
        .finish(
            persisted.lease(),
            AiRunCompletion::new(AiRunState::Completed, "supervised_test", None, None)
                .expect("test completion should validate"),
        )
        .await
        .expect("renewed supervised fence should complete the run");
}

#[tokio::test]
async fn approved_wait_reopens_exact_provider_turn_and_checkpoints_mutation_continuation() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("supervised-resume-response".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "supervised-resume-call".to_owned(),
            tool_id: "records.update".to_owned(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "supervised-resume-call".to_owned(),
            delta: "{\"recordId\":\"56\"}".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "supervised-resume-call".to_owned(),
            arguments: json!({"recordId": "56"}),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("supervised-resume-response".to_owned()),
        },
    ])
    .await;
    let provider_executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    let provider_result = provider_executor
        .execute(&fixture.lease, supervised_tool_plan(&fixture))
        .await
        .expect("supervised provider call should normalize");
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_supervised_tool_result",
        "none",
        "egress-v1",
    )
    .expect("supervised result route should validate");
    let rule_resolver = Arc::new(TestRuleResolver::default());
    let checkpoint_service = Arc::new(OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        rule_resolver,
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1024, Duration::minutes(5))
            .expect("checkpoint limits should validate"),
    ));
    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(4, 4).expect("loop limits should validate"),
    );
    assert!(matches!(
        guard
            .observe_provider_turn(&provider_result)
            .expect("provider turn should bind"),
        AiAgentLoopTurn::ToolCalls { call_count: 1, .. }
    ));
    let (rules, usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
    let checkpointed = checkpoint_service
        .persist_provider_turn(
            &fixture.lease,
            &provider_result,
            &fixture.scope,
            "supervised-resume-test",
            &route,
            &rules,
            usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("provider turn should be protected before approval parking");
    let approval_service = OrmAiApprovalService::new(
        fixture.database.clone(),
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowApprovals),
        Arc::new(fixture.runtime.tool_catalog().clone()),
        agql_auth::RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: Vec::new(),
            allowed_acr: Vec::new(),
            required_amr: Vec::new(),
            required_context: None,
            match_mode: agql_auth::AssuranceMatchMode::All,
        },
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(SystemClock),
    );
    let consequential = Arc::new(OrmAiConsequentialToolCallService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        approval_service.clone(),
        Arc::new(PreviewBuilder),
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
    ));
    let context = AiApplicationToolCallContext::new(
        0,
        0,
        fixture.scope.clone(),
        "supervised-resume-test",
        provider_result.budget_reservation_id().0.to_string(),
    )
    .expect("supervised context should validate");
    let requested = consequential
        .request_approval(
            &checkpointed,
            &provider_result,
            context,
            OffsetDateTime::now_utc() + Duration::minutes(5),
            false,
        )
        .await
        .expect("supervised call should park for approval");
    let pending = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: requested.approval_id().0,
                decision: AiApprovalDecision::Approve,
                expected_version: pending.row_version,
            },
        )
        .await
        .expect("human approval should persist");
    let claimed = fixture
        .run_service
        .claim_next_approved("supervised-resume-worker")
        .await
        .expect("approved-wait claim should stay safe")
        .expect("approved wait should be claimable");
    let resume = OrmAiSupervisedResumeService::new(
        fixture.run_service.clone(),
        checkpoint_service.clone(),
        consequential,
    );
    let outcome = resume
        .execute_claimed(&claimed)
        .await
        .expect("approved mutation and continuation should complete");
    let protected = outcome
        .checkpointed()
        .expect("continuation should be durably protected");
    assert_eq!(outcome.tool_call_id(), requested.tool_call_id());
    assert_eq!(protected.provider_turns(), 1);
    assert_eq!(protected.total_tool_calls(), 1);
    assert_eq!(protected.rule_usage().provider_calls(), 1);
    assert_eq!(protected.rule_usage().steps(), 2);
    assert_eq!(protected.lease().state(), AiRunState::Running);
    assert_eq!(fixture.mock.request_count(), 1);
    let checkpoint =
        AiRunCheckpointRecord::find_by_id(&fixture.database, &protected.checkpoint_id())
            .await
            .expect("supervised checkpoint lookup should succeed")
            .expect("supervised checkpoint should exist");
    assert_eq!(
        checkpoint.checkpoint_kind,
        "supervised_tool_batch_persisted"
    );
    let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
        .await
        .expect("supervised tool lookup should succeed")
        .expect("supervised tool should remain durable");
    let swapped_checkpoint_id = Uuid::new_v4();
    let swapped_state = json!({"test": "write-cannot-be-read-only"});
    let swapped_hash = coordinator_checkpoint_hash(
        protected.lease().run_id(),
        protected.lease().attempt_id(),
        protected.lease().lease_generation(),
        swapped_checkpoint_id,
        "tool_batch_persisted",
        call.provider_kind
            .as_deref()
            .expect("provider kind should bind"),
        call.provider_model
            .as_deref()
            .expect("provider model should bind"),
        call.provider_response_id.as_deref(),
        call.budget_reservation_id
            .expect("provider budget should bind"),
        &swapped_state,
    )
    .expect("test checkpoint hash should build");
    assert!(matches!(
        fixture
            .run_service
            .append_coordinator_checkpoint(
                protected.lease(),
                PreparedCoordinatorCheckpoint {
                    native_binding: None,
                    id: swapped_checkpoint_id,
                    checkpoint_kind: "tool_batch_persisted".to_owned(),
                    provider_kind: call
                        .provider_kind
                        .clone()
                        .expect("provider kind should bind"),
                    provider_model: call
                        .provider_model
                        .clone()
                        .expect("provider model should bind"),
                    provider_response_id: call.provider_response_id.clone(),
                    retained_response_profile: None,
                    budget_reservation_id: call
                        .budget_reservation_id
                        .expect("provider budget should bind"),
                    protected_state: swapped_state,
                    checkpoint_hash: swapped_hash,
                    completed_tools: vec![PreparedCoordinatorCheckpointTool {
                        id: call.id,
                        provider_call_id: call.provider_call_id.clone(),
                        tool_id: call.tool_id.clone(),
                        result_egress_manifest_hash: call
                            .result_egress_manifest_hash
                            .clone()
                            .expect("result manifest should bind"),
                    }],
                },
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        checkpoint_service.adopt_tool_batch(protected.lease()).await,
        Err(AiError::Conflict)
    ));
    let run_id = protected.lease().run_id();
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id.0)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            lease_expires_at: Some(Some(0)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                Ok(())
            })
        })
        .await
        .expect("generated ORM should expire the supervised checkpoint fixture");
    let recovery = fixture
        .run_service
        .recover_expired_leases()
        .await
        .expect("supervised checkpoint recovery should requeue exact evidence");
    assert_eq!(recovery.recovery_required, 0);
    assert_eq!(recovery.checkpoint_requeued, 1);
    let replacement = fixture
        .run_service
        .claim_next("supervised-checkpoint-adopter")
        .await
        .expect("replacement supervised claim should succeed")
        .expect("checkpointed mutation should be immediately eligible");
    assert_eq!(
        replacement.lease_generation(),
        protected.lease().lease_generation() + 1
    );
    let running = fixture
        .run_service
        .start(&replacement)
        .await
        .expect("replacement supervised claim should start");
    let adopted = checkpoint_service
        .adopt_supervised_tool_batch(&running)
        .await
        .expect("supervised checkpoint should revalidate")
        .expect("supervised checkpoint should be adoptable");
    assert_eq!(adopted.approval_id(), requested.approval_id());
    assert_eq!(adopted.tool_call_id(), requested.tool_call_id());
    assert_eq!(adopted.provider_turns(), 1);
    assert_eq!(adopted.total_tool_calls(), 1);
    assert_eq!(adopted.continuation_result_count(), 1);
    assert_eq!(fixture.mock.request_count(), 1);
    let consumed = checkpoint_service
        .consume_supervised_before_provider(&running, &adopted)
        .await
        .expect("supervised checkpoint should consume once");
    assert!(consumed.latest_checkpoint_id().is_none());
    assert!(matches!(
        checkpoint_service
            .consume_supervised_before_provider(&consumed, &adopted)
            .await,
        Err(AiError::Conflict)
    ));
    let run = AiRunRecord::find_by_id(&fixture.database, &run_id.0)
        .await
        .expect("recovered run lookup should succeed")
        .expect("recovered run should exist");
    assert_eq!(run.state, AiRunState::Running.as_str());
}

#[tokio::test]
async fn ambiguous_supervised_resolver_execution_is_never_replayed() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("ambiguous-supervised-response".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "ambiguous-supervised-call".to_owned(),
            tool_id: "records.update".to_owned(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "ambiguous-supervised-call".to_owned(),
            delta: "{\"recordId\":\"55\"}".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "ambiguous-supervised-call".to_owned(),
            arguments: json!({"recordId": "55"}),
        },
        ProviderEvent::Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("ambiguous-supervised-response".to_owned()),
        },
    ])
    .await;
    let (service, requested) = stage_approved_supervised_call(&fixture).await;
    fixture.fail_execution.store(true, Ordering::SeqCst);
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_supervised_tool_result",
        "none",
        "egress-v1",
    )
    .expect("recovery route should validate");
    let outcome = service
        .execute_approved(
            requested.lease(),
            requested.approval_id(),
            requested.tool_call_id(),
            route,
        )
        .await
        .expect("ambiguous execution should close durably");
    assert!(matches!(
        outcome,
        AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id }
            if tool_call_id == requested.tool_call_id()
    ));
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
    let (session_events, inbox_events) = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let session_events = tx
                    .query::<AiSessionEventRecord>()
                    .default_order()
                    .limit(32)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let inbox_events = tx
                    .query::<AiInboxEventRecord>()
                    .default_order()
                    .limit(32)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((session_events, inbox_events))
            })
        })
        .await
        .expect("tool and terminal lifecycle should query");
    let started = session_events
        .iter()
        .filter(|event| event.event_type == "application_tool_started")
        .collect::<Vec<_>>();
    let terminal = session_events
        .iter()
        .filter(|event| event.event_type == "run_recovery_required")
        .collect::<Vec<_>>();
    assert_eq!(started.len(), 1);
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].run_id, Some(run.id));
    assert!(started[0].sequence < terminal[0].sequence);
    assert_eq!(
        inbox_events
            .iter()
            .filter(|event| event.event_type == "run_recovery_required")
            .count(),
        1
    );
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should remain auditable");
    assert_eq!(approval.state, "consumed");
    assert_eq!(approval.consumed_uses, 1);
    let call = AiToolCallRecord::find_by_id(&fixture.database, &requested.tool_call_id().0)
        .await
        .expect("tool lookup should succeed")
        .expect("tool should remain auditable");
    assert_eq!(call.state, "executing");
    assert!(call.protected_result.is_none());
    assert!(matches!(
        service
            .execute_approved(
                requested.lease(),
                requested.approval_id(),
                requested.tool_call_id(),
                AiToolResultEgressRoute::new(
                    "mock-profile",
                    "local-mock",
                    AiDestinationTrust::Local,
                    "continue_supervised_tool_result",
                    "none",
                    "egress-v1",
                )
                .expect("replay route should validate"),
            )
            .await,
        Err(AiError::Conflict)
    ));
}

#[test]
fn ordinary_provider_plan_still_rejects_custom_tools() {
    let request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec![],
        input: vec![],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "fingerprint".to_owned(),
            description: "Read records".to_owned(),
            parameters: json!({"type": "object"}),
            strict: true,
            defer_loading: false,
        }],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let scope = AiScope::new("test", "test");
    let budget = AiBudgetReservationRequest {
        scope: scope.clone(),
        session_id,
        run_id,
        attempt_id: Uuid::new_v4(),
        lease_generation: 1,
        provider_kind: ProviderKind::OpenAiCompatible,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test".to_owned(),
        estimate: AiBudgetAmounts {
            runs: 1,
            ..Default::default()
        },
        idempotency_key: "test".to_owned(),
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(1),
    };
    let manifest = AiEgressManifest {
        provider_profile_id: "test".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope,
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: vec![],
        estimated_bytes: 0,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    assert!(matches!(
        AiProviderCallPlan::new(
            ProviderKind::OpenAiCompatible,
            request,
            budget,
            vec![manifest],
            "test"
        ),
        Err(AiError::InvalidInput(_))
    ));
}

#[test]
fn parked_wait_request_is_opaque_exact_and_provider_retained_only() {
    let principal = AuthPrincipal::User(AuthUser {
        user_id: "parked-wait-owner".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    });
    let lease = AiRunLease::test_running(principal.reference());
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAi,
        "parked-wait-profile",
        "coordinator-test-model",
        "a".repeat(64),
        "responses/v1",
        "b".repeat(64),
    )
    .expect("test provider-session descriptor should validate");
    let binding_id = Uuid::new_v4();
    let claim = AiProviderSessionClaim {
        binding_id,
        session_id: lease.session_id(),
        run_id: lease.run_id(),
        attempt_id: lease.attempt_id(),
        run_lease_generation: lease.lease_generation(),
        binding_claim_generation: 4,
        binding_row_version: 7,
        claim_expires_at: lease.lease_expires_at(),
        through_message_sequence: 1,
        transcript_fingerprint: "c".repeat(64),
        principal_reference: lease.principal_reference().clone(),
        descriptor,
    };
    let result = AiProviderCallResult::test_result(
        &lease,
        None,
        "parked-provider-response",
        vec![("parked-call", "records.read", json!({"id": 7}))],
    )
    .test_with_provider_session_claim(claim);
    let checkpoint_id = Uuid::new_v4();
    let request = result
        .provider_session_wait_park_request(
            &lease,
            AiProviderSessionWaitIdentity::approval(AiApprovalId::new()),
            checkpoint_id,
            "d".repeat(64),
        )
        .expect("exact retained result should produce an opaque park request");
    assert_eq!(request.binding_id(), binding_id);
    assert_eq!(request.run_id(), lease.run_id());
    assert_eq!(request.attempt_id(), lease.attempt_id());
    assert_eq!(request.source_checkpoint_id(), checkpoint_id);
    assert_eq!(request.source_checkpoint_fingerprint(), "d".repeat(64));
    assert!(crate::valid_sha256(request.continuation_fingerprint()));
    assert!(!format!("{request:?}").contains("parked-provider-response"));
    assert!(!format!("{request:?}").contains("records.read"));

    let mut stateless = result.clone();
    stateless.request_snapshot.continuation_mode = ModelContinuationMode::StatelessReplay;
    assert!(matches!(
        stateless.provider_session_wait_park_request(
            &lease,
            AiProviderSessionWaitIdentity::approval(AiApprovalId::new()),
            checkpoint_id,
            "d".repeat(64),
        ),
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        result.provider_session_wait_park_request(
            &lease,
            AiProviderSessionWaitIdentity::approval(AiApprovalId::new()),
            checkpoint_id,
            "not-a-fingerprint",
        ),
        Err(AiError::Conflict)
    ));
}
