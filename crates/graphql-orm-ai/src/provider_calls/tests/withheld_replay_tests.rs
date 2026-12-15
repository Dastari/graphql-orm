//! Withheld subscription results replayed as markers.

use super::*;

#[tokio::test]
async fn a_withheld_replayed_result_is_dispatched_as_a_marker_and_never_resent_after_restart() {
    let fixture = fixture_with_event_batches([
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted {
                call_id: "stateless-history-call-1".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "stateless-history-call-1".to_owned(),
                arguments: json!({"recordId": "54"}),
            },
            ProviderEvent::Usage {
                input_tokens: 18,
                output_tokens: 5,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ],
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted {
                call_id: "stateless-history-call-2".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "stateless-history-call-2".to_owned(),
                arguments: json!({"recordId": "55"}),
            },
            ProviderEvent::Usage {
                input_tokens: 28,
                output_tokens: 6,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ],
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted {
                call_id: "stateless-history-call-3".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "stateless-history-call-3".to_owned(),
                arguments: json!({"recordId": "56"}),
            },
            ProviderEvent::Usage {
                input_tokens: 38,
                output_tokens: 7,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ],
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::TextDelta {
                text: "done".to_owned(),
            },
            ProviderEvent::Usage {
                input_tokens: 38,
                output_tokens: 7,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ],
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
    let tool_service = OrmAiApplicationToolCallService::new(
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
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_authorized_tool_result",
        "none",
        "egress-v1",
    )
    .expect("tool-result route should validate");
    let checkpoint_service = || {
        OrmAiCoordinatorCheckpointService::new(
            fixture.run_service.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
                .expect("checkpoint limits should validate"),
        )
    };
    let writer = checkpoint_service();
    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
    );

    let first_result = provider_executor
        .execute(&fixture.lease, stateless_tool_plan(&fixture))
        .await
        .expect("first stateless provider turn should normalize");
    assert_eq!(
        guard
            .observe_provider_turn(&first_result)
            .expect("first stateless tool turn should bind"),
        AiAgentLoopTurn::ToolCalls {
            provider_turn_index: 0,
            call_count: 1,
        }
    );
    let (rules, first_provider_rule_usage) =
        test_rule_checkpoint(&fixture.scope, &[&first_result], 0);
    let first_lease = writer
        .persist_provider_turn(
            &fixture.lease,
            &first_result,
            &fixture.scope,
            "stateless-history",
            &route,
            &rules,
            first_provider_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("first stateless provider turn should checkpoint");
    let first_tool = tool_service
        .execute_read_only(
            &first_lease,
            &first_result,
            AiApplicationToolCallContext::new(
                0,
                0,
                fixture.scope.clone(),
                "stateless-history",
                "stateless-history-provider-turn-1",
            )
            .expect("first tool context should validate"),
            route.clone(),
        )
        .await
        .expect("first historical tool should execute through the resolver");
    guard
        .observe_tool_result(&first_tool)
        .expect("first historical output should match");
    let first_continuation = guard
        .continuation()
        .expect("first stateless batch should continue");
    let (_, first_batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&first_result], 1);
    let first_batch_lease = writer
        .persist_tool_batch(
            first_tool.lease(),
            &first_result,
            std::slice::from_ref(&first_tool),
            &first_continuation,
            &fixture.scope,
            "stateless-history",
            &route,
            &rules,
            first_batch_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("first stateless batch should checkpoint");
    let first_checkpoint_id = first_batch_lease
        .latest_checkpoint_id()
        .expect("first stateless checkpoint should link");
    let first_consumed_lease = writer
        .consume_before_provider(&first_batch_lease, first_checkpoint_id)
        .await
        .expect("first stateless batch should consume exactly once");

    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("tool should remain registered");
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let next_request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: Vec::new(),
        input: Vec::new(),
        continuation: None,
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: vec![ModelToolDefinition {
            tool_id: descriptor.id.as_str().to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: descriptor.fingerprint.clone(),
            description: descriptor.description.clone(),
            parameters: descriptor.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        }],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let mut next_base = plan(&fixture);
    next_base.budget.idempotency_key = format!("provider:{}:2", fixture.lease.attempt_id());
    let mut second_plan = AiProviderCallPlan::new_continuation_with_tools(
        next_base.provider_kind,
        next_request,
        next_base.budget,
        next_base.transfers,
        "stateless-history-provider-turn-2",
        first_continuation,
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("second stateless plan should bind historical output");
    second_plan.transfers[0].estimated_bytes = second_plan.request.conservative_egress_bytes();
    let second_result = provider_executor
        .execute(&first_consumed_lease, second_plan)
        .await
        .expect("second stateless provider turn should reauthorize replay");
    assert_eq!(
        guard
            .observe_provider_turn(&second_result)
            .expect("second stateless tool turn should bind"),
        AiAgentLoopTurn::ToolCalls {
            provider_turn_index: 1,
            call_count: 1,
        }
    );
    let (_, second_provider_rule_usage) =
        test_rule_checkpoint(&fixture.scope, &[&first_result, &second_result], 1);
    let second_lease = writer
        .persist_provider_turn(
            &first_consumed_lease,
            &second_result,
            &fixture.scope,
            "stateless-history",
            &route,
            &rules,
            second_provider_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("second stateless provider turn should checkpoint");
    let second_tool = tool_service
        .execute_read_only(
            &second_lease,
            &second_result,
            AiApplicationToolCallContext::new(
                1,
                0,
                fixture.scope.clone(),
                "stateless-history",
                "stateless-history-provider-turn-2",
            )
            .expect("second tool context should validate"),
            route.clone(),
        )
        .await
        .expect("second historical tool should execute through the resolver");
    guard
        .observe_tool_result(&second_tool)
        .expect("second historical output should match");
    let second_continuation = guard
        .continuation()
        .expect("second stateless batch should continue");
    assert_eq!(second_continuation.replay_transfers().len(), 1);
    let (_, second_batch_rule_usage) =
        test_rule_checkpoint(&fixture.scope, &[&first_result, &second_result], 2);
    let second_batch_lease = writer
        .persist_tool_batch(
            second_tool.lease(),
            &second_result,
            std::slice::from_ref(&second_tool),
            &second_continuation,
            &fixture.scope,
            "stateless-history",
            &route,
            &rules,
            second_batch_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("second stateless batch should checkpoint full history");
    let second_consumed_lease = writer
        .consume_before_provider(
            &second_batch_lease,
            second_batch_lease
                .latest_checkpoint_id()
                .expect("second stateless checkpoint should link"),
        )
        .await
        .expect("second stateless batch should consume");
    let mut third_base = plan(&fixture);
    third_base.budget.idempotency_key = format!("provider:{}:3", fixture.lease.attempt_id());
    let third_request = ModelRequest {
        input: Vec::new(),
        continuation: None,
        ..second_result.request_snapshot.clone()
    };
    let mut third_plan = AiProviderCallPlan::new_continuation_with_tools(
        third_base.provider_kind,
        third_request,
        third_base.budget,
        third_base.transfers,
        "stateless-history-provider-turn-3",
        second_continuation,
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("third stateless plan should bind the replayed history");
    third_plan.transfers[0].estimated_bytes = third_plan.request.conservative_egress_bytes();
    let previous_output = match third_plan.request.continuation.as_ref() {
        Some(ModelContinuation::StatelessConversation { messages, .. }) => messages
            .iter()
            .find_map(|message| match message {
                ModelConversationMessage::Tool {
                    call_id, output, ..
                } if call_id == "stateless-history-call-1" => Some(output.clone()),
                _ => None,
            })
            .expect("the first result is replayed history"),
        _ => panic!("stateless history"),
    };
    let previous_bytes = previous_output.to_string().len();
    let original_transfer = third_plan.transfers[1].clone();
    let bytes_before = third_plan.egress_requirement().expect("egress quote").bytes;
    let budget_before = third_plan.budget.estimate;
    // The coordinator's final admission refused the first result: it is
    // withheld from the replayed history, and the guard follows.
    let before = third_plan.continuation_chain_reference();
    assert_eq!(
        third_plan.withhold_subscription_results(&[crate::AiWithheldSubscriptionResult::new(
            "stateless-history-call-1",
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
        )]),
        Ok(true)
    );
    guard
        .rebind_withheld_history(before.as_deref(), third_plan.continuation_chain_reference())
        .expect("the guard follows the withheld history");
    let requirement = third_plan
        .egress_requirement()
        .expect("withheld egress quote");
    assert!(requirement.bytes < bytes_before);
    assert_eq!(third_plan.transfers[0].estimated_bytes, requirement.bytes);
    assert_eq!(third_plan.transfers[0].estimated_tokens, requirement.tokens);
    assert_eq!(third_plan.budget.estimate, budget_before);
    assert_eq!(
        third_plan.transfers[1],
        withheld_replay_manifest(
            &original_transfer,
            "stateless-history-call-1",
            "records.read",
            &withheld_subscription_output(
                crate::AiSubscriptionResultRefusal::AuthorityRevoked,
                previous_bytes,
            )
            .expect("withheld marker"),
        )
        .expect("replacement transfer")
    );
    assert!(
        third_plan
            .transfers
            .iter()
            .all(|manifest| { !manifest.sources.contains(&original_transfer.sources[0]) })
    );
    let third_result = provider_executor
        .execute(&second_consumed_lease, third_plan)
        .await
        .expect("the real executor dispatches the withheld history");
    let sent = serde_json::to_string(&third_result.request_snapshot).expect("snapshot");
    assert!(
        !sent.contains(&previous_output.to_string()),
        "the withheld payload never reaches the provider"
    );
    let ModelContinuation::StatelessConversation { messages, .. } = third_result
        .request_snapshot
        .continuation
        .as_ref()
        .expect("stateless history was sent")
    else {
        panic!("stateless history");
    };
    let withheld_output = messages
        .iter()
        .find_map(|message| match message {
            ModelConversationMessage::Tool {
                call_id, output, ..
            } if call_id == "stateless-history-call-1" => Some(output.clone()),
            _ => None,
        })
        .expect("the history entry stays");
    assert_eq!(
        Some(withheld_output),
        withheld_subscription_output(
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
            previous_bytes,
        )
    );
    assert_eq!(
        guard
            .observe_provider_turn(&third_result)
            .expect("the third turn chains from the withheld history"),
        AiAgentLoopTurn::ToolCalls {
            provider_turn_index: 2,
            call_count: 1,
        }
    );
    // A restarted adopter must accept the marker and preserve it in
    // the continuation without restoring the original result.
    let (_, third_provider_rule_usage) = test_rule_checkpoint(
        &fixture.scope,
        &[&first_result, &second_result, &third_result],
        2,
    );
    let third_lease = writer
        .persist_provider_turn(
            &second_consumed_lease,
            &third_result,
            &fixture.scope,
            "stateless-history",
            &route,
            &rules,
            third_provider_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("third stateless provider turn should checkpoint");
    let third_tool = tool_service
        .execute_read_only(
            &third_lease,
            &third_result,
            AiApplicationToolCallContext::new(
                2,
                0,
                fixture.scope.clone(),
                "stateless-history",
                "stateless-history-provider-turn-3",
            )
            .expect("third tool context should validate"),
            route.clone(),
        )
        .await
        .expect("third tool should execute");
    guard
        .observe_tool_result(&third_tool)
        .expect("third output should match");
    let third_continuation = guard
        .continuation()
        .expect("third stateless batch should continue");
    assert!(
        !serde_json::to_string(&third_continuation.checkpoint_value())
            .expect("checkpoint")
            .contains(&previous_output.to_string()),
        "the persisted continuation keeps the marker, not the payload"
    );
    let (_, third_batch_rule_usage) = test_rule_checkpoint(
        &fixture.scope,
        &[&first_result, &second_result, &third_result],
        3,
    );
    let third_batch_lease = writer
        .persist_tool_batch(
            third_tool.lease(),
            &third_result,
            std::slice::from_ref(&third_tool),
            &third_continuation,
            &fixture.scope,
            "stateless-history",
            &route,
            &rules,
            third_batch_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("third stateless batch should checkpoint");
    let restarted = checkpoint_service();
    let adopted = restarted
        .adopt_tool_batch(&third_batch_lease)
        .await
        .expect("the restarted adopter validates the marker")
        .expect("linked stateless history");
    assert_eq!(
        adopted.continuation().checkpoint_value(),
        third_continuation.checkpoint_value()
    );

    let consumed = restarted
        .consume_before_provider(&third_batch_lease, adopted.checkpoint_id())
        .await
        .expect("restarted adopter consumes the checkpoint");
    let mut fourth_base = plan(&fixture);
    fourth_base.budget.idempotency_key = format!("provider:{}:4", fixture.lease.attempt_id());
    let fourth = AiProviderCallPlan::new_continuation_with_tools(
        fourth_base.provider_kind,
        ModelRequest {
            input: Vec::new(),
            continuation: None,
            ..third_result.request_snapshot.clone()
        },
        fourth_base.budget,
        fourth_base.transfers,
        "stateless-history-provider-turn-4",
        adopted.continuation().clone(),
        fixture.runtime.tool_catalog(),
        &policy,
    )
    .expect("the marker is usable on the next turn");
    let result = provider_executor
        .execute(&consumed, fourth)
        .await
        .expect("the restarted replay dispatches");
    let sent = serde_json::to_string(&result.request_snapshot).expect("request");
    assert!(!sent.contains(&previous_output.to_string()));
    assert_eq!(fixture.mock.request_count(), 4);
}

#[tokio::test]
async fn revoked_brokered_wait_replays_a_marker_across_checkpoint_recovery() {
    use crate::orm_subscription_waits::BrokeredReplayFixture;

    let tool_events = |call_id: &str, tool_id: &str, arguments| {
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted {
                call_id: call_id.to_owned(),
                tool_id: tool_id.to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: call_id.to_owned(),
                arguments,
            },
            ProviderEvent::Usage {
                input_tokens: 18,
                output_tokens: 5,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ]
    };
    let fixture = fixture_with_event_batches([
        tool_events("before-recovery", "records.read", json!({"recordId": "55"})),
        tool_events("after-recovery", "records.read", json!({"recordId": "56"})),
    ])
    .await;
    let rules = test_rules(fixture.scope.clone());
    let initial_rules =
        AiAgentRuleResolution::new(rules.clone(), OffsetDateTime::now_utc()).unwrap();
    let wait = BrokeredReplayFixture::new(
        fixture.database.clone(),
        fixture.principal.clone(),
        fixture.scope.clone(),
        rules.clone(),
        fixture.audit.clone(),
    )
    .await;
    let writer = Arc::new(OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(TestRuleResolver::default()),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30)).unwrap(),
    ));
    let adopter = AiSubscriptionCheckpointAdopter::new(wait.waits.clone(), writer.clone());
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
    );
    let tool_service = OrmAiApplicationToolCallService::new(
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
        .unwrap(),
    );
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_authorized_tool_result",
        "none",
        "egress-v1",
    )
    .unwrap();
    let loop_limits = AiAgentLoopLimits::new(4, 4).unwrap();
    let correlation = "brokered-wait-replay";
    let wait_call = "brokered-wait-call";
    let catalog = fixture.runtime.tool_catalog();
    let descriptor = catalog
        .descriptor(&AiToolId::parse("records.read").unwrap())
        .unwrap();
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let mut initial = stateless_tool_plan(&fixture);
    let (delivery, arguments) = wait
        .load(
            &fixture.lease,
            initial.provider_kind.clone(),
            &initial.request.model,
            initial.request.tools.clone(),
        )
        .await;
    fixture.mock.prepend_event_batch(tool_events(
        wait_call,
        AI_CAPABILITY_EXECUTE_TOOL_ID,
        arguments,
    ));
    let surface = delivery.current_surface();
    initial.request.tools = delivery.current_tools();
    initial.transfers[0].estimated_bytes = initial.request.conservative_egress_bytes();
    let initial = AiProviderCallPlan::new_with_capability_surface(
        initial.provider_kind,
        initial.request,
        initial.budget,
        initial.transfers,
        correlation,
        &surface,
        catalog,
        &policy,
        &fixture.generated_target_policy,
    )
    .unwrap();
    let first = executor
        .execute(&fixture.lease, initial)
        .await
        .expect("provider requests a brokered wait");
    let first_usage = AiRuleRunUsage::default()
        .accept_provider_with_web_searches(first.usage(), 0, &initial_rules)
        .unwrap();
    let parked_from = writer
        .persist_provider_turn(
            &fixture.lease,
            &first,
            &fixture.scope,
            correlation,
            &route,
            &rules,
            first_usage,
            1,
            1,
        )
        .await
        .expect("the registration turn is checkpointed");
    let context = AiSubscriptionWaitRegistrationContext::new(
        fixture.scope.clone(),
        correlation,
        route.clone(),
        initial_rules.clone(),
        first_usage.accept_tool_calls(1, &initial_rules).unwrap(),
        1,
        1,
    )
    .unwrap()
    .with_capability_delivery(delivery);
    wait.waits
        .register_wait(&parked_from, &first, context)
        .await
        .expect("the wait parks");
    assert_eq!(
        AiRunRecord::find_by_id(&fixture.database, &parked_from.run_id().0)
            .await
            .unwrap()
            .unwrap()
            .state,
        AiRunState::WaitingSubscription.as_str()
    );
    wait.queue_event().await;
    let delivery_claim = fixture
        .run_service
        .claim_next("wait-delivery")
        .await
        .unwrap()
        .unwrap();
    let mut lease = fixture.run_service.start(&delivery_claim).await.unwrap();
    assert!(lease.lease_generation() > parked_from.lease_generation());

    let mut delivered_output = None;
    let mut delivered_turn_budget = None;
    for turn in 2..=3 {
        let adopted = adopter
            .adopt_tool_batch(&lease)
            .await
            .expect("the batch adopts")
            .unwrap();
        assert_eq!(adopted.provider_turns(), turn - 1);
        let reference = adopted.continuation().chain_reference().unwrap();
        let mut guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )
        .unwrap();
        lease = adopter
            .consume_before_provider(&lease, adopted.checkpoint_id())
            .await
            .unwrap();
        let mut base = stateless_tool_plan(&fixture);
        base.budget.attempt_id = lease.attempt_id();
        base.budget.lease_generation = lease.lease_generation();
        base.budget.idempotency_key = format!("provider:{}:{turn}", lease.attempt_id());
        base.request.input.clear();
        base.request.instructions.clear();
        base.request.tools = surface.tools().to_vec();
        let mut plan = AiProviderCallPlan::new_continuation_with_capability_surface(
            base.provider_kind,
            base.request,
            base.budget,
            base.transfers,
            correlation,
            adopted.continuation().clone(),
            &surface,
            catalog,
            &policy,
            &fixture.generated_target_policy,
        )
        .expect("the current surface contains all historical tool definitions");
        let withheld = adopter.admit_subscription_results(&lease).await.unwrap();
        if turn == 2 {
            assert!(withheld.is_empty());
            let ModelInputBlock::ToolResult { output, .. } = &plan.request.input[0] else {
                panic!("the wait result is delivered on its resumed attempt");
            };
            delivered_output = Some(output.clone());
        } else {
            assert_eq!(
                withheld,
                vec![AiWithheldSubscriptionResult::new(
                    wait_call,
                    AiSubscriptionResultRefusal::AuthorityRevoked,
                )]
            );
            let before = plan.continuation_chain_reference();
            assert_eq!(plan.withhold_subscription_results(&withheld), Ok(true));
            guard
                .rebind_withheld_history(before.as_deref(), plan.continuation_chain_reference())
                .unwrap();
        }
        let result = executor
            .execute(&lease, plan)
            .await
            .expect("the real provider executor dispatches");
        if turn == 2 {
            delivered_turn_budget = Some(result.budget_reservation_id().0);
        } else {
            let Some(ModelContinuation::StatelessConversation { messages, .. }) =
                &result.request_snapshot.continuation
            else {
                panic!("stateless replay")
            };
            let old = delivered_output.as_ref().unwrap();
            assert!(messages.iter().any(|message| matches!(message,
                ModelConversationMessage::Tool { call_id, tool_id, output, .. }
                if call_id == wait_call && tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID
                    && Some(output.clone()) == withheld_subscription_output(
                        AiSubscriptionResultRefusal::AuthorityRevoked, old.to_string().len(),
                    ) && output != old
            )));
        }
        assert_eq!(
            guard.observe_provider_turn(&result).unwrap(),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index: turn - 1,
                call_count: 1,
            }
        );
        let resolution =
            AiAgentRuleResolution::new(rules.clone(), OffsetDateTime::now_utc()).unwrap();
        let provider_usage = adopted
            .rule_usage()
            .accept_provider_with_web_searches(result.usage(), 0, &resolution)
            .unwrap();
        let provider_lease = writer
            .persist_provider_turn(
                &lease,
                &result,
                &fixture.scope,
                correlation,
                &route,
                &rules,
                provider_usage,
                turn,
                turn,
            )
            .await
            .unwrap();
        let tool = tool_service
            .execute_read_only(
                &provider_lease,
                &result,
                AiApplicationToolCallContext::new(
                    turn - 1,
                    0,
                    fixture.scope.clone(),
                    correlation,
                    "ordinary-tool",
                )
                .unwrap(),
                route.clone(),
            )
            .await
            .expect("the ordinary read completes through the resolver");
        guard.observe_tool_result(&tool).unwrap();
        let continuation = guard.continuation().unwrap();
        let batch_usage = provider_usage.accept_tool_calls(1, &resolution).unwrap();
        let batch = writer
            .persist_tool_batch(
                tool.lease(),
                &result,
                std::slice::from_ref(&tool),
                &continuation,
                &fixture.scope,
                correlation,
                &route,
                &rules,
                batch_usage,
                turn,
                turn,
            )
            .await
            .expect("the batch is persisted by its current attempt");
        if turn == 2 {
            wait.revoke();
        }
        lease = recover_brokered_replay_batch(&fixture, &batch).await;
    }

    let adopted = adopter
        .adopt_tool_batch(&lease)
        .await
        .expect("the fresh attempt accepts history from all three fences")
        .unwrap();
    assert_eq!(adopted.provider_turns(), 3);
    assert_eq!(adopted.total_tool_calls(), 3);
    assert!(matches!(
        replay_tool_source(&adopted.continuation().replay_transfers()[0]),
        Some((ReplayToolSource::Subscription(_), Some(_)))
    ));
    assert_eq!(fixture.mock.request_count(), 3);
    let read = adopt_with_each_row_hidden(&fixture, lease.run_id().0, async |run_service| {
        OrmAiCoordinatorCheckpointService::new(
            run_service,
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30)).unwrap(),
        )
        .adopt_tool_batch(&lease)
        .await
        .map(|adopted| assert!(adopted.is_some()))
    })
    .await;
    for entity in ["AiRunAttemptRecord", "AiSubscriptionWaiterRecord"] {
        assert!(read.contains(entity), "{entity}: {read:?}");
    }
    // The outcome of the replayed wait is read without a row policy, but
    // row-level security can hide it like any other row.
    let outcome = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
        .limit(2)
        .fetch_all()
        .await
        .unwrap();
    let [outcome] = outcome.as_slice() else {
        panic!("one wait has one outcome")
    };
    let move_outcome = async |waiter_id: Uuid| {
        AiSubscriptionWaitAdoptionRecord::update_by_id(
            &fixture.database,
            &outcome.id,
            UpdateAiSubscriptionWaitAdoptionRecordInput {
                waiter_id: Some(waiter_id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    };
    move_outcome(Uuid::new_v4()).await;
    for (filtered, refused) in [(true, false), (false, true)] {
        let rows = crate::hidden_rows_test_policy::HiddenRows::default();
        let database = if filtered {
            rows.guard(&fixture.database)
        } else {
            fixture.database.clone()
        };
        let adopted = OrmAiCoordinatorCheckpointService::new(
            OrmAiRunService::new(
                database,
                Arc::new(SystemClock),
                AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                    .unwrap(),
            ),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(TestRuleResolver::default()),
            Arc::new(SystemClock),
            AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30)).unwrap(),
        )
        .adopt_tool_batch(&lease)
        .await;
        assert!(
            match adopted {
                Err(AiError::NotFound) => refused,
                Err(AiError::PersistenceFailed) => !refused,
                _ => false,
            },
            "filtered={filtered}"
        );
    }
    move_outcome(outcome.waiter_id).await;

    // The retained budget still names the original generation. A
    // different attempt in the same run cannot vouch for that turn.
    let budget_id = delivered_turn_budget.unwrap();
    let incorrect_attempt = lease.attempt_id();
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let budget = tx
                    .find_by_id::<AiBudgetReservationRecord>(&budget_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                assert!(matches!(
                    tx.compare_and_swap::<AiBudgetReservationRecord>(
                        &budget.id,
                        budget.row_version,
                        AiBudgetReservationRecordWhereInput::default(),
                        UpdateAiBudgetReservationRecordInput {
                            attempt_id: Some(incorrect_attempt),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?,
                    ConditionalUpdateOutcome::Updated(_)
                ));
                Ok(())
            })
        })
        .await
        .unwrap();
    assert!(matches!(
        adopter.adopt_tool_batch(&lease).await,
        Err(AiError::Conflict)
    ));
}

async fn recover_brokered_replay_batch(fixture: &Fixture, batch: &AiRunLease) -> AiRunLease {
    let run_id = batch.run_id().0;
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                assert!(matches!(
                    tx.compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            lease_expires_at: Some(Some(0)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?,
                    ConditionalUpdateOutcome::Updated(_)
                ));
                Ok(())
            })
        })
        .await
        .unwrap();
    let recovery = fixture.run_service.recover_expired_leases().await.unwrap();
    assert_eq!(recovery.checkpoint_requeued, 1);
    assert_eq!(recovery.recovery_required, 0);
    let lease = fixture
        .run_service
        .claim_next("checkpoint-recovery-worker")
        .await
        .unwrap()
        .unwrap();
    assert!(lease.lease_generation() > batch.lease_generation());
    assert_ne!(lease.attempt_id(), batch.attempt_id());
    fixture.run_service.start(&lease).await.unwrap()
}
