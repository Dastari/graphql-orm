//! Classified static and automatic mutation execution.

use super::*;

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
async fn refused_transient_manifest_never_creates_a_run_tool_call_record() {
    // A previously compiled profile treats the update argument as a
    // normal tool input. The current owning SDL declares it transient.
    let marked_sdl = STATIC_TOOL_SDL.replace(
        "updateRecord(id: ID!)",
        "updateRecord(id: ID! @transientInput)",
    );
    let rule = crate::AiDisclosureRule::exportable(DataClassification::Internal);
    let disclosure = AiDisclosureSchema::new(
        "record-update-v1",
        AiDisclosureShape::object(
            rule,
            [(
                "updateRecord".to_owned(),
                AiDisclosureShape::object(
                    rule,
                    [("recordId".to_owned(), AiDisclosureShape::scalar(rule))],
                ),
            )],
        ),
    )
    .unwrap();
    let profile = crate::AiGraphqlToolProfile::automatic_mutation(
        "reviewed-update",
        "updateRecord",
        "Update one reviewed record",
        vec![crate::AiGraphqlSelection::scalar("recordId")],
        disclosure,
        4_096,
        1,
        AiToolRisk::NonIdempotentWrite,
        false,
    )
    .unwrap()
    .with_inputs([crate::AiGraphqlProfileInput::string(
        "RecordId",
        "Record identifier",
        true,
        1,
        64,
    )])
    .with_arguments([crate::AiGraphqlArgumentPlan::new(
        "id",
        crate::AiGraphqlArgumentValue::input("RecordId"),
    )]);
    let mut builder = crate::AiGraphqlToolManifestBuilder::new(
        "records",
        GraphqlExecutionTargetId::parse("local-application").unwrap(),
        STATIC_TOOL_SDL,
    )
    .unwrap();
    builder.add_custom_profile(profile).unwrap();
    let mut manifest = builder.build().unwrap();
    manifest.finished_schema_fingerprint = crate::finished_schema_fingerprint(&marked_sdl);
    let entry = &mut manifest.entries[0];
    let mut contract = entry.descriptor.graphql_contract.clone().unwrap();
    contract.schema_fingerprint = manifest.finished_schema_fingerprint.clone();
    entry.descriptor = entry.descriptor.clone().with_graphql_contract(contract);
    let id = entry.descriptor.id.clone();
    let fingerprint = entry.descriptor.fingerprint.clone();
    manifest.fingerprint = crate::canonical_json_hash(&json!({
        "format": "graphql-orm-ai-graphql-tool-manifest-v1",
        "version": manifest.version,
        "subgraph_id": manifest.subgraph_id,
        "finished_schema_fingerprint": manifest.finished_schema_fingerprint,
        "entries": manifest.entries,
    }));

    let mut tools = AiToolCatalog::new();
    assert!(matches!(
        manifest.register_into(
            &marked_sdl,
            &mut tools,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            &crate::DenyAllAiGeneratedGraphqlOperationPolicy,
        ),
        Err(AiError::InvalidConfiguration(message))
            if message == "GraphQL tool document maps a transient argument at Mutation.updateRecord"
    ));
    let fixture = fixture_with_tools_and_egress(
        MockProvider::new(Vec::new()),
        Arc::new(AllowAccess),
        None,
        None,
        false,
        true,
        Some((tools, Arc::new(AllowEgress))),
    )
    .await;
    let mut result = AiProviderCallResult::test_result(
        &fixture.lease,
        None,
        "transient-response",
        vec![(
            "transient-call",
            id.as_str(),
            json!({"RecordId": "request-only-value"}),
        )],
    );
    result.tool_calls[0].tool_fingerprint = fingerprint;
    let service = automatic_mutation_service(&fixture, fixture.audit.clone());
    let outcome = service
        .execute_automatic_mutation(
            &fixture.lease,
            &result,
            automatic_mutation_context(&fixture),
            automatic_mutation_route(),
        )
        .await;
    assert!(matches!(outcome, Err(AiError::Forbidden)), "{outcome:?}");
    assert_eq!(fixture.completed_executions.load(Ordering::SeqCst), 0);
    assert!(
        AiToolCallRecord::query(fixture.database.pool())
            .limit(10)
            .fetch_all()
            .await
            .unwrap()
            .is_empty()
    );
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
    // The run records the started mutation, so no failure allows a retry.
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.effect_free_generation, Some(0));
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
        assert_eq!(calls[0].state, "recovery_required");
        assert_eq!(
            calls[0].authorization_code.as_deref(),
            Some("automatic_mutation_uncertain")
        );
        assert!(calls[0].completed_at.is_some());
        assert!(calls[0].protected_result.is_none());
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
