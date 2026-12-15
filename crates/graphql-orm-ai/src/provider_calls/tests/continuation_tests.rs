//! Registered and stateless tool-result continuation and checkpoint adoption.

use super::*;

#[tokio::test]
async fn registered_tool_result_is_protected_audited_fenced_and_chainable() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("tool-response-1".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "call-1".to_owned(),
            delta: "{\"recordId\":\"54\"}".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "call-1".to_owned(),
            arguments: json!({"recordId": "54"}),
        },
        ProviderEvent::Usage {
            input_tokens: 18,
            output_tokens: 7,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("tool-response-1".to_owned()),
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
        .execute(&fixture.lease, tool_plan(&fixture))
        .await
        .expect("registered tool request should normalize");
    assert_eq!(provider_result.tool_calls().len(), 1);

    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
    );
    assert_eq!(
        guard
            .observe_provider_turn(&provider_result)
            .expect("first tool turn should bind"),
        AiAgentLoopTurn::ToolCalls {
            provider_turn_index: 0,
            call_count: 1,
        }
    );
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
    let call_context = AiApplicationToolCallContext::new(
        0,
        0,
        fixture.scope.clone(),
        "tool-loop-test",
        "provider-turn-1",
    )
    .expect("test call context should validate");
    let route = AiToolResultEgressRoute::new(
        "mock-profile",
        "local-mock",
        AiDestinationTrust::Local,
        "continue_authorized_tool_result",
        "none",
        "egress-v1",
    )
    .expect("test tool-result route should validate");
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
    let (rules, provider_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 0);
    let checkpointed_lease = checkpoint_service
        .persist_provider_turn(
            &fixture.lease,
            &provider_result,
            &fixture.scope,
            "tool-loop-test",
            &route,
            &rules,
            provider_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("provider result should be durably checkpointed");
    let persisted = service
        .execute_read_only(
            &checkpointed_lease,
            &provider_result,
            call_context,
            route.clone(),
        )
        .await
        .expect("tool should execute through the resolver and durable fence");
    assert_eq!(persisted.state(), AiApplicationToolCallState::Completed);
    guard
        .observe_tool_result(&persisted)
        .expect("durable result should match the pending provider call");

    let mut record = AiToolCallRecord::find_by_id(&fixture.database, &persisted.id().0)
        .await
        .expect("tool call lookup should succeed")
        .expect("tool call should exist");
    assert_eq!(record.state, "completed");
    assert_eq!(record.provider_call_id, "call-1");
    assert_eq!(
        record.authorization_policy_version.as_deref(),
        Some("tool-policy-v1")
    );
    assert!(record.result_egress_decision_id.is_some());
    assert_eq!(
        record
            .protected_arguments
            .as_ref()
            .and_then(|value| value.get("protection"))
            .and_then(serde_json::Value::as_str),
        Some("database_managed")
    );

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
        .expect("session lifecycle events should load");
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
    let inbox_events = AiInboxEventRecord::query(fixture.database.pool())
        .filter(AiInboxEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(fixture.lease.session_id().0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(100)
        .fetch_all()
        .await
        .expect("inbox lifecycle events should load");
    assert_eq!(
        inbox_events
            .iter()
            .filter(|event| event.event_type == "application_tool_started")
            .count(),
        1
    );
    assert_eq!(
        inbox_events
            .iter()
            .filter(|event| event.event_type == "application_tool_completed")
            .count(),
        1
    );

    let preview_allowed = Arc::new(AtomicBool::new(true));
    let preview_service = OrmAiToolCallResultPreviewService::new(
        fixture.database.clone(),
        fixture.runtime.clone(),
        Arc::new(RecordIdPreviewAuthorizer(preview_allowed.clone())),
    );
    let preview = preview_service
        .result_preview(
            &fixture.principal,
            AiToolCallResultPreviewInput {
                session_id: fixture.lease.session_id().0,
                tool_call_id: persisted.id().0,
            },
        )
        .await
        .expect("current owner preview should resolve")
        .expect("reviewed browser preview should be present");
    assert_eq!(preview.run_id, fixture.lease.run_id().0);
    assert_eq!(preview.tool_id, "records.read");
    assert_eq!(
        preview.arguments.map(|arguments| arguments.0),
        Some(json!({"recordId": "54"}))
    );
    assert_eq!(preview.preview.0, json!({"record": {"recordId": "54"}}));
    // Delegated and sessionless request credentials never read a preview
    // through the full user they were derived from.
    for grant_kind in [
        agql_auth::AccessTokenGrantKind::SessionBoundDelegation,
        agql_auth::AccessTokenGrantKind::Sessionless,
    ] {
        let AuthPrincipal::User(mut refused) = fixture.principal.clone() else {
            unreachable!("tool fixture principal is a user session")
        };
        refused.token_claims.grant_kind = Some(grant_kind);
        refused.token_claims.actor = Some(agql_auth::ActorIdentity {
            sub: "ai-coordinator".to_owned(),
            amr: vec!["service".to_owned()],
        });
        assert!(matches!(
            preview_service
                .result_preview(
                    &AuthPrincipal::User(refused),
                    AiToolCallResultPreviewInput {
                        session_id: fixture.lease.session_id().0,
                        tool_call_id: persisted.id().0,
                    },
                )
                .await,
            Err(AiError::ReauthorizationFailed)
        ));
    }
    let result_only_preview_service = OrmAiToolCallResultPreviewService::new(
        fixture.database.clone(),
        fixture.runtime.clone(),
        Arc::new(ResultOnlyPreviewAuthorizer),
    );
    let result_only_preview = result_only_preview_service
        .result_preview(
            &fixture.principal,
            AiToolCallResultPreviewInput {
                session_id: fixture.lease.session_id().0,
                tool_call_id: persisted.id().0,
            },
        )
        .await
        .expect("result-only host preview should resolve")
        .expect("reviewed result preview should remain present");
    assert_eq!(result_only_preview.arguments, None);
    assert_eq!(
        result_only_preview.preview.0,
        json!({"record": {"recordId": "54"}})
    );
    // A host-bound projection resolves the stamped reference before
    // disclosure; a refusing projector discloses nothing.
    struct RefuseProjection;
    impl crate::AiPrincipalProjector for RefuseProjection {
        fn namespace(&self, _: &AuthPrincipal) -> Result<crate::AiPrincipalNamespace, AiError> {
            Err(AiError::Forbidden)
        }
    }
    let preview_input = AiToolCallResultPreviewInput {
        session_id: fixture.lease.session_id().0,
        tool_call_id: persisted.id().0,
    };
    let projected_preview = OrmAiToolCallResultPreviewService::new(
        fixture.database.clone(),
        fixture.runtime.clone(),
        Arc::new(RecordIdPreviewAuthorizer(preview_allowed.clone())),
    )
    .with_principal_projection(Arc::new(crate::AiPrincipalProjection::fixed(
        crate::AiPrincipalNamespace::new("host:preview").expect("namespace"),
    )))
    .result_preview(&fixture.principal, preview_input)
    .await
    .expect("projected owner preview should resolve")
    .expect("projected preview should be present");
    assert_eq!(
        projected_preview.preview.0,
        json!({"record": {"recordId": "54"}})
    );
    assert!(matches!(
        OrmAiToolCallResultPreviewService::new(
            fixture.database.clone(),
            fixture.runtime.clone(),
            Arc::new(RecordIdPreviewAuthorizer(preview_allowed.clone())),
        )
        .with_principal_projection(Arc::new(crate::AiPrincipalProjection::new(Arc::new(
            RefuseProjection
        ))))
        .result_preview(&fixture.principal, preview_input)
        .await,
        Err(AiError::ReauthorizationFailed)
    ));
    let successful_protected_result = record
        .protected_result
        .clone()
        .expect("successful result should remain protected");
    let successful_authorization_policy_version = record.authorization_policy_version.clone();
    let successful_authorization_state_digest = record.authorization_state_digest.clone();
    let successful_disclosure_schema_fingerprint = record.disclosure_schema_fingerprint.clone();
    let successful_result_classification = record.result_classification.clone();
    let protection_policy = fixture
        .runtime
        .content_protection_policy_resolver()
        .resolve(&fixture.principal, &fixture.scope)
        .await
        .expect("test protection policy should resolve");
    let safe_failure =
        AiApplicationToolFailureEnvelope::new(AiApplicationToolFailureCode::AuthorizationDenied)
            .to_json();
    let protected_safe_failure = fixture
        .runtime
        .content_protector()
        .protect(
            &protection_policy,
            &ContentProtectionContext {
                entity: "graphql_orm_ai_tool_calls".to_owned(),
                row_id: record.id.to_string(),
                field: "protected_result".to_owned(),
                scope: fixture.scope.clone(),
            },
            safe_failure.clone(),
        )
        .await
        .expect("safe failure should protect");
    record = fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            let protected_safe_failure = serde_json::to_value(protected_safe_failure)
                .expect("protected failure should serialize");
            Box::pin(async move {
                match tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            protected_result: Some(Some(protected_safe_failure)),
                            authorization_code: Some(Some(
                                AiApplicationToolFailureCode::AuthorizationDenied
                                    .as_str()
                                    .to_owned(),
                            )),
                            authorization_policy_version: Some(None),
                            authorization_state_digest: Some(None),
                            result_classification: Some(Some("public".to_owned())),
                            state: Some("execution_failed".to_owned()),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                    _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                }
            })
        })
        .await
        .expect("test call should become one safe failure");
    fixture.tool_policy_version.store(0, Ordering::SeqCst);
    assert!(matches!(
        preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await,
        Err(AiError::Forbidden)
    ));
    fixture.tool_policy_version.store(1, Ordering::SeqCst);
    let failed_preview = preview_service
        .result_preview(
            &fixture.principal,
            AiToolCallResultPreviewInput {
                session_id: fixture.lease.session_id().0,
                tool_call_id: persisted.id().0,
            },
        )
        .await
        .expect("safe failed preview should resolve")
        .expect("safe failed preview should be visible");
    assert_eq!(failed_preview.classification, "public");
    assert_eq!(
        failed_preview.arguments.map(|arguments| arguments.0),
        Some(json!({"recordId": "54"}))
    );
    assert_eq!(failed_preview.preview.0, safe_failure);
    let no_preview_descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.update").expect("tool ID should parse"))
        .expect("fixture should register a tool without browser preview");
    assert!(no_preview_descriptor.browser_result_preview.is_none());
    let failed_tool_id = record.tool_id.clone();
    let failed_tool_fingerprint = record.tool_fingerprint.clone();
    let no_preview_fingerprint = no_preview_descriptor.fingerprint.clone();
    record = fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                match tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            tool_id: Some("records.update".to_owned()),
                            tool_fingerprint: Some(no_preview_fingerprint),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                    _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                }
            })
        })
        .await
        .expect("test failure should bind a descriptor without browser preview");
    assert!(
        preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("missing browser opt-in should be non-disclosing")
            .is_none()
    );
    record = fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                match tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            tool_id: Some(failed_tool_id),
                            tool_fingerprint: Some(failed_tool_fingerprint),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                    _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                }
            })
        })
        .await
        .expect("test failure should restore its preview descriptor");
    record = fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                match tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            state: Some("egress_denied".to_owned()),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                    _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                }
            })
        })
        .await
        .expect("test failure should become egress-denied");
    assert!(
        preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("egress denial should be non-disclosing")
            .is_none()
    );
    record = fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                match tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            state: Some("execution_failed".to_owned()),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                    _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                }
            })
        })
        .await
        .expect("test failure should restore its execution-failed state");
    record = fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                match tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            protected_result: Some(Some(successful_protected_result)),
                            authorization_code: Some(Some("allowed".to_owned())),
                            authorization_policy_version: Some(
                                successful_authorization_policy_version,
                            ),
                            authorization_state_digest: Some(successful_authorization_state_digest),
                            disclosure_schema_fingerprint: Some(
                                successful_disclosure_schema_fingerprint,
                            ),
                            result_classification: Some(successful_result_classification),
                            state: Some("completed".to_owned()),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                    _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                }
            })
        })
        .await
        .expect("test call should restore its successful result");
    assert!(matches!(
        preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: Uuid::new_v4(),
                    tool_call_id: persisted.id().0,
                },
            )
            .await,
        Err(AiError::NotFound)
    ));
    let foreign_principal = AuthPrincipal::from(
        AuthUser::new("foreign-preview-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("other-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    assert!(matches!(
        preview_service
            .result_preview(
                &foreign_principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await,
        Err(AiError::ReauthorizationFailed)
    ));
    preview_allowed.store(false, Ordering::SeqCst);
    assert!(
        preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("current policy denial should be non-disclosing")
            .is_none()
    );
    assert_eq!(
        record
            .protected_result
            .as_ref()
            .and_then(|value| value.get("protection"))
            .and_then(serde_json::Value::as_str),
        Some("database_managed")
    );

    let continuation = guard
        .continuation()
        .expect("all exact tool results should permit one continuation");
    let (_, batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&provider_result], 1);
    let batch_lease = checkpoint_service
        .persist_tool_batch(
            persisted.lease(),
            &provider_result,
            std::slice::from_ref(&persisted),
            &continuation,
            &fixture.scope,
            "tool-loop-test",
            &route,
            &rules,
            batch_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("complete tool batch should be durably checkpointed");
    let run = AiRunRecord::find_by_id(&fixture.database, &batch_lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    let checkpoint_id = run
        .latest_checkpoint_id
        .expect("run should link the protected tool-batch checkpoint");
    let checkpoint = AiRunCheckpointRecord::find_by_id(&fixture.database, &checkpoint_id)
        .await
        .expect("checkpoint lookup should succeed")
        .expect("checkpoint should exist");
    assert_eq!(checkpoint.checkpoint_kind, "tool_batch_persisted");
    assert!(checkpoint.protected_state.is_some());
    let adopted = checkpoint_service
        .adopt_tool_batch(&batch_lease)
        .await
        .expect("current authority should validate the exact tool batch")
        .expect("linked tool batch should be adoptable");
    assert_eq!(adopted.checkpoint_id(), checkpoint_id);
    assert_eq!(adopted.provider_turns(), 1);
    assert_eq!(adopted.total_tool_calls(), 1);
    assert_eq!(adopted.scope(), &fixture.scope);
    let batch_lease = checkpoint_service
        .consume_before_provider(&batch_lease, adopted.checkpoint_id())
        .await
        .expect("validated checkpoint should be consumed once");
    assert_eq!(batch_lease.latest_checkpoint_id(), None);
    assert!(matches!(
        checkpoint_service
            .consume_before_provider(&batch_lease, checkpoint_id)
            .await,
        Err(AiError::Conflict)
    ));
    let descriptor = fixture
        .runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.read").expect("tool ID should parse"))
        .expect("tool should remain registered");
    let mut next_request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec!["Continue after the tool result".to_owned()],
        input: Vec::new(),
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: mixed_read_definitions(&fixture),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    policy.bind(AiToolPolicyBinding {
        tool_id: descriptor.id.clone(),
        fingerprint: descriptor.fingerprint.clone(),
        enabled: true,
    });
    let forged_base = plan(&fixture);
    let forged_request = ModelRequest {
        continuation: Some(ModelContinuation::ProviderResponse {
            response_id: "tool-response-1".to_owned(),
        }),
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        input: vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: descriptor.id.as_str().to_owned(),
            output: json!({"record": "forged"}),
        }],
        ..next_request.clone()
    };
    assert!(matches!(
        AiProviderCallPlan::new_with_tools(
            forged_base.provider_kind,
            forged_request,
            forged_base.budget,
            forged_base.transfers,
            "forged-continuation",
            fixture.runtime.tool_catalog(),
            &policy,
        ),
        Err(AiError::InvalidInput(_))
    ));
    let base = plan(&fixture);
    let next_plan = AiProviderCallPlan::new_continuation_with_read_capabilities(
        base.provider_kind,
        next_request,
        base.budget,
        base.transfers,
        "tool-loop-continuation",
        continuation,
        fixture.runtime.tool_catalog(),
        &policy,
        &fixture.generated_target_policy,
    )
    .expect("continuation should bind request and result manifests");
    assert_eq!(
        read_rule_binding_snapshot(&next_plan),
        read_rule_binding_snapshot(&mixed_read_plan(&fixture)),
        "provider-retained continuation must preserve both exact read capability bindings",
    );
    next_request = next_plan.request;
    assert!(matches!(
        next_request.continuation,
        Some(ModelContinuation::ProviderResponse { ref response_id })
            if response_id == "tool-response-1"
    ));
    assert!(matches!(
        next_request.input.as_slice(),
        [ModelInputBlock::ToolResult { call_id, tool_id, .. }]
            if call_id == "call-1" && tool_id == "records.read"
    ));
    next_request
        .validate()
        .expect("exact continuation request should validate");
    assert_eq!(
        next_plan
            .transfers
            .iter()
            .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
            .count(),
        1
    );

    assert!(matches!(
        fixture.run_service.heartbeat(&fixture.lease).await,
        Err(AiError::Conflict)
    ));
    fixture
        .run_service
        .finish(
            &batch_lease,
            AiRunCompletion::new(AiRunState::Completed, "tool_loop_test", None, None)
                .expect("test completion should validate"),
        )
        .await
        .expect("renewed tool fence should complete the run");
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let outcome = tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &record.id,
                        record.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            protected_arguments: Some(None),
                            protected_result: Some(None),
                            protected_result_source: Some(None),
                            payload_purged_at: Some(Some(
                                OffsetDateTime::now_utc().unix_timestamp(),
                            )),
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
        .expect("tool payload should purge transactionally");
    preview_allowed.store(true, Ordering::SeqCst);
    assert!(
        preview_service
            .result_preview(
                &fixture.principal,
                AiToolCallResultPreviewInput {
                    session_id: fixture.lease.session_id().0,
                    tool_call_id: persisted.id().0,
                },
            )
            .await
            .expect("purged preview should remain non-disclosing")
            .is_none()
    );
}

#[tokio::test]
async fn stateless_tool_batch_is_checkpointed_and_consumed_without_response_id() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::ToolCallStarted {
            call_id: "stateless-call-1".to_owned(),
            tool_id: "records.read".to_owned(),
        },
        ProviderEvent::ToolCallCompleted {
            call_id: "stateless-call-1".to_owned(),
            arguments: json!({"recordId": "54"}),
        },
        ProviderEvent::Usage {
            input_tokens: 18,
            output_tokens: 5,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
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
    let result = provider_executor
        .execute(&fixture.lease, stateless_tool_plan(&fixture))
        .await
        .expect("stateless tool turn should normalize");
    assert_eq!(result.provider_response_id(), None);
    assert!(result.uses_stateless_continuation());

    let mut guard = AiAgentLoopGuard::new(
        &fixture.lease,
        AiAgentLoopLimits::new(4, 4).expect("test loop limits should validate"),
    );
    assert_eq!(
        guard
            .observe_provider_turn(&result)
            .expect("stateless turn should bind"),
        AiAgentLoopTurn::ToolCalls {
            provider_turn_index: 0,
            call_count: 1,
        }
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
    let rule_resolver = Arc::new(TestRuleResolver::default());
    let checkpoint_service = OrmAiCoordinatorCheckpointService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        rule_resolver.clone(),
        Arc::new(SystemClock),
        AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30))
            .expect("checkpoint limits should validate"),
    );
    let (rules, provider_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&result], 0);
    let lease = checkpoint_service
        .persist_provider_turn(
            &fixture.lease,
            &result,
            &fixture.scope,
            "stateless-tool-loop",
            &route,
            &rules,
            provider_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("stateless provider turn should checkpoint");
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
    let persisted = tool_service
        .execute_read_only(
            &lease,
            &result,
            AiApplicationToolCallContext::new(
                0,
                0,
                fixture.scope.clone(),
                "stateless-tool-loop",
                "stateless-provider-turn-1",
            )
            .expect("tool context should validate"),
            route.clone(),
        )
        .await
        .expect("stateless tool should execute through the resolver");
    guard
        .observe_tool_result(&persisted)
        .expect("tool output should match the stateless turn");
    let continuation = guard
        .continuation()
        .expect("complete stateless batch should continue");
    assert_eq!(
        continuation.checkpoint_value()["continuation"]["type"],
        "stateless_conversation"
    );
    let (_, batch_rule_usage) = test_rule_checkpoint(&fixture.scope, &[&result], 1);
    let lease = checkpoint_service
        .persist_tool_batch(
            persisted.lease(),
            &result,
            std::slice::from_ref(&persisted),
            &continuation,
            &fixture.scope,
            "stateless-tool-loop",
            &route,
            &rules,
            batch_rule_usage,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
        .expect("stateless tool batch should checkpoint");
    let checkpoint_id = lease
        .latest_checkpoint_id()
        .expect("stateless checkpoint should be linked");
    let checkpoint = AiRunCheckpointRecord::find_by_id(&fixture.database, &checkpoint_id)
        .await
        .expect("checkpoint lookup should succeed")
        .expect("checkpoint should exist");
    assert_eq!(checkpoint.provider_response_id, None);
    rule_resolver.fingerprint_version.store(1, Ordering::SeqCst);
    assert!(matches!(
        checkpoint_service.adopt_tool_batch(&lease).await,
        Err(AiError::ReauthorizationFailed)
    ));
    rule_resolver.fingerprint_version.store(0, Ordering::SeqCst);
    {
        // No answer about the principal, or about a linked row, is not a
        // refusal. A refusal that the identity service names stays one.
        struct Failing(fn() -> agql_auth::AuthError);
        #[async_trait]
        impl CurrentPrincipalResolver for Failing {
            async fn resolve(
                &self,
                _reference: &agql_auth::PrincipalReference,
            ) -> agql_auth::AuthResult<ResolvedPrincipal> {
                Err((self.0)())
            }
        }
        struct Unopened(crate::ContentProtectionError);
        #[async_trait]
        impl crate::AiContentProtector for Unopened {
            async fn protect(
                &self,
                _: &AiContentProtectionPolicy,
                _: &crate::ContentProtectionContext,
                _: serde_json::Value,
            ) -> Result<crate::ProtectedContentEnvelope, crate::ContentProtectionError>
            {
                Err(self.0)
            }

            async fn open(
                &self,
                _: &AiContentProtectionPolicy,
                _: &crate::ContentProtectionContext,
                _: &crate::ProtectedContentEnvelope,
            ) -> Result<serde_json::Value, crate::ContentProtectionError> {
                Err(self.0)
            }
        }
        let protected_service =
            |run_service,
             resolver: Arc<dyn CurrentPrincipalResolver>,
             protector: Arc<dyn crate::AiContentProtector>| {
                OrmAiCoordinatorCheckpointService::new(
                    run_service,
                    resolver,
                    Arc::new(AllowAccess),
                    Arc::new(ProtectionPolicy),
                    protector,
                    rule_resolver.clone(),
                    Arc::new(SystemClock),
                    AiCoordinatorCheckpointLimits::new(256 * 1_024, Duration::seconds(30)).unwrap(),
                )
            };
        let service = |run_service, resolver| {
            protected_service(
                run_service,
                resolver,
                Arc::new(DatabaseManagedContentProtector),
            )
        };
        // Damaged content is a refusal, a key that is not available is not.
        for (error, refused) in [
            (crate::ContentProtectionError::ValidationFailed, true),
            (crate::ContentProtectionError::KeyUnavailable, false),
            (crate::ContentProtectionError::PolicyNotReady, false),
            (crate::ContentProtectionError::Unsupported, false),
        ] {
            let result = protected_service(
                fixture.run_service.clone(),
                Arc::new(Resolver(fixture.principal.clone())),
                Arc::new(Unopened(error)),
            )
            .adopt_tool_batch(&lease)
            .await;
            let Err(result) = result else {
                panic!("{error:?}")
            };
            assert_eq!(
                !crate::run_state::is_operational_failure(&result),
                refused,
                "{error:?}: {result:?}"
            );
        }
        let unanswered = service(
            fixture.run_service.clone(),
            Arc::new(Failing(|| agql_auth::AuthError::AuthServiceUnavailable)),
        );
        assert!(matches!(
            unanswered.adopt_tool_batch(&lease).await,
            Err(AiError::PersistenceFailed)
        ));
        let refused = service(
            fixture.run_service.clone(),
            Arc::new(Failing(|| agql_auth::AuthError::Forbidden)),
        );
        assert!(matches!(
            refused.adopt_tool_batch(&lease).await,
            Err(AiError::ReauthorizationFailed)
        ));
        for (entity, id, consumes) in [
            ("AiRunCheckpointRecord", checkpoint_id, true),
            ("AiSessionRecord", lease.session_id().0, false),
        ] {
            let rows = crate::hidden_rows_test_policy::HiddenRows::default();
            rows.hide(entity, id);
            let hidden = service(
                OrmAiRunService::new(
                    rows.guard(&fixture.database),
                    Arc::new(SystemClock),
                    AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                        .unwrap(),
                ),
                Arc::new(Resolver(fixture.principal.clone())),
            );
            let adopted = hidden.adopt_tool_batch(&lease).await;
            assert!(
                matches!(adopted, Err(AiError::PersistenceFailed)),
                "{entity}"
            );
            if consumes {
                let consumed = hidden.consume_before_provider(&lease, checkpoint_id).await;
                assert!(matches!(consumed, Err(AiError::PersistenceFailed)));
            }
        }
    }
    let adopted = checkpoint_service
        .adopt_tool_batch(&lease)
        .await
        .expect("stateless batch should validate for adoption")
        .expect("linked stateless batch should be adoptable");
    assert_eq!(adopted.provider_turns(), 1);
    assert_eq!(adopted.total_tool_calls(), 1);
    *rule_resolver.renew_during_adoption.lock().unwrap() = Some(fixture.run_service.clone());
    assert!(matches!(
        checkpoint_service.adopt_tool_batch(&lease).await,
        Err(AiError::Conflict)
    ));
    let lease = rule_resolver.renewed_lease.lock().unwrap().take().unwrap();
    {
        let clock = FixedClock::new(lease.lease_expires_at() - Duration::SECOND);
        let service = OrmAiRunService::new(
            fixture.database.clone(),
            Arc::new(clock.clone()),
            AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8).unwrap(),
        );
        // Hold the in-memory store's only connection until the lease expires.
        let connection = fixture.database.pool().acquire().await.unwrap();
        let mut consume = std::pin::pin!(service.consume_adoption_checkpoint(
            &lease,
            checkpoint_id,
            "tool_batch_persisted",
        ));
        assert!(futures::poll!(consume.as_mut()).is_pending());
        clock.advance_seconds(1);
        drop(connection);
        assert!(matches!(consume.await, Err(AiError::Conflict)));
        let row = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.latest_checkpoint_id, Some(checkpoint_id));
        assert_eq!(
            row.lease_expires_at,
            Some(lease.lease_expires_at().unix_timestamp())
        );
    }
    let consumed = checkpoint_service
        .consume_before_provider(&lease, checkpoint_id)
        .await
        .expect("the renewed fence should consume the stateless checkpoint");
    assert_eq!(consumed.latest_checkpoint_id(), None);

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
    let base = plan(&fixture);
    let next = AiProviderCallPlan::new_continuation_with_read_capabilities(
        base.provider_kind,
        ModelRequest {
            model: "mock-model".to_owned(),
            instructions: Vec::new(),
            input: Vec::new(),
            continuation: None,
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: mixed_read_definitions(&fixture),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(100),
        },
        base.budget,
        base.transfers,
        "stateless-continuation",
        continuation,
        fixture.runtime.tool_catalog(),
        &policy,
        &fixture.generated_target_policy,
    )
    .expect("stateless continuation plan should remain exact");
    assert_eq!(
        read_rule_binding_snapshot(&next),
        read_rule_binding_snapshot(&mixed_read_plan(&fixture)),
        "stateless continuation must preserve both exact read capability bindings",
    );
    assert!(matches!(
        next.request.continuation,
        Some(ModelContinuation::StatelessConversation { .. })
    ));
    let exact_final_bytes = next
        .request
        .conservative_provider_egress_bytes(&next.provider_kind)
        .expect("final stateless request should size");
    let requirement = next
        .egress_requirement()
        .expect("sealed requirement should size");
    assert_eq!(requirement.bytes, exact_final_bytes);
    assert_eq!(requirement.tokens, exact_final_bytes);
    assert_eq!(
        next.transfers
            .iter()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .expect("inference manifest should exist")
            .estimated_bytes,
        exact_final_bytes,
        "opaque history and tool results must be included before authorization"
    );
    assert_eq!(
        next.transfers
            .iter()
            .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
            .count(),
        1
    );
}

#[tokio::test]
async fn stateless_checkpoint_adoption_validates_every_historical_tool_turn() {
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
    let first_lease = checkpoint_service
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
    let first_batch_lease = checkpoint_service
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
    let first_consumed_lease = checkpoint_service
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
    let second_lease = checkpoint_service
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
    let second_batch_lease = checkpoint_service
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
    let adopted = checkpoint_service
        .adopt_tool_batch(&second_batch_lease)
        .await
        .expect("every protected historical binding should validate")
        .expect("complete stateless history should be adoptable");
    assert_eq!(adopted.provider_turns(), 2);
    assert_eq!(adopted.total_tool_calls(), 2);
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&second_batch_lease.run_id().0)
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
        .expect("generated ORM should expire the recovery fixture");
    let recovery = fixture
        .run_service
        .recover_expired_leases()
        .await
        .expect("stateless checkpoint should reconcile");
    assert_eq!(recovery.checkpoint_requeued, 1);
    assert_eq!(recovery.recovery_required, 0);
    let replacement = fixture
        .run_service
        .claim_next("stateless-history-adopter")
        .await
        .expect("replacement claim should succeed")
        .expect("stateless checkpoint should be immediately eligible");
    assert_eq!(replacement.lease_generation(), 2);
    assert!(matches!(
        checkpoint_service.adopt_tool_batch(&replacement).await,
        Err(AiError::Conflict)
    ));
    let replacement = fixture.run_service.start(&replacement).await.unwrap();
    let restored = checkpoint_service
        .adopt_tool_batch(&replacement)
        .await
        .expect("new fence should revalidate all stateless history")
        .expect("restored stateless checkpoint should be adoptable");
    assert_eq!(restored.provider_turns(), 2);
    assert_eq!(restored.total_tool_calls(), 2);
    let read = adopt_with_each_row_hidden(&fixture, replacement.run_id().0, async |run_service| {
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
        .adopt_tool_batch(&replacement)
        .await
        .map(|adopted| assert!(adopted.is_some()))
    })
    .await;
    assert_eq!(
        read,
        BTreeSet::from([
            "AiBudgetReservationRecord",
            "AiEgressEventRecord",
            "AiRunAttemptRecord",
            "AiRunCheckpointRecord",
            "AiRunStepRecord",
            "AiSessionRecord",
            "AiToolCallRecord",
        ])
    );
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let call = tx
                    .find_by_id::<AiToolCallRecord>(&first_tool.id().0)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &call.id,
                        call.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            result_egress_manifest_hash: Some(Some("0".repeat(64))),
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
        .expect("generated ORM should mutate the adversarial fixture");
    assert!(matches!(
        checkpoint_service.adopt_tool_batch(&replacement).await,
        Err(AiError::Conflict)
    ));
    assert_eq!(fixture.mock.request_count(), 2);
}
