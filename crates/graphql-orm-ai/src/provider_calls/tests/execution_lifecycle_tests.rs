use super::*;

#[tokio::test]
async fn budget_denial_happens_before_transport_and_leaves_no_reservation() {
    let fixture = fixture(Vec::new()).await;
    let policy = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiBudgetPolicyRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("policy query should succeed")
        .into_iter()
        .next()
        .expect("the fixture seeds one budget policy");
    AiBudgetPolicyRecord::update_by_id(
        &fixture.database,
        &policy.id,
        UpdateAiBudgetPolicyRecordInput {
            maximum_input_tokens: Some(Some(10)),
            ..Default::default()
        },
    )
    .await
    .expect("policy ceiling should narrow below the planned estimate");

    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    let error = executor
        .execute(&fixture.lease, plan(&fixture))
        .await
        .expect_err("an over-ceiling reservation must be denied");

    assert!(matches!(error, AiError::PreTransportBudgetDenied));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn only_a_provider_that_stores_responses_feeds_the_stored_response_ledger() {
    // The default plan mode is provider-retained even with
    // `store_responses = false`; that alone must not record a response
    // OpenAI never stored.
    let fixture = fixture(Vec::new()).await;
    let mut result = AiProviderCallResult::test_result(&fixture.lease, None, "resp_1", vec![]);
    assert_eq!(result.provider_kind, ProviderKind::OpenAi);
    assert_eq!(
        result.request_snapshot.continuation_mode,
        ModelContinuationMode::ProviderRetained
    );
    assert_eq!(result.retained_response_profile(), None);
    result.provider_retains_responses = true;
    assert_eq!(
        result.retained_response_profile().as_deref(),
        Some(result.model_inference_manifest.provider_profile_id.as_str())
    );

    // The executor reads the declaration from the provider that sends
    // the request.
    for retains in [false, true] {
        let mock = MockProvider::new(vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("resp_store_check".to_owned()),
            },
            ProviderEvent::TextDelta {
                text: "done".to_owned(),
            },
            ProviderEvent::Usage {
                input_tokens: 1,
                output_tokens: 1,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("resp_store_check".to_owned()),
            },
        ])
        .with_capabilities(ProviderCapabilities {
            streaming: true,
            structured_output: true,
            provider_retained_continuation: retains,
            local: true,
            ..ProviderCapabilities::default()
        });
        let fixture = fixture_with_provider(mock).await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
                .expect("test provider limits should validate"),
        );
        let result = executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .expect("provider call should complete");
        assert_eq!(result.provider_retains_responses, retains);
    }
}

#[tokio::test]
async fn post_reservation_budget_binding_denial_releases_before_transport() {
    let fixture = fixture(Vec::new()).await;
    let mut plan = plan(&fixture);
    // The plan was valid when authored, but this adversarial mutation asks
    // the executor to authorize more output than the reservation holds.
    // The executor must release the already-created reservation before it
    // returns the proof-bearing pre-transport denial.
    plan.request.maximum_output_tokens = Some(101);

    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    let error = executor
        .execute(&fixture.lease, plan)
        .await
        .expect_err("a reservation that does not authorize the request must be denied");

    assert!(matches!(error, AiError::PreTransportBudgetDenied));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
}

#[tokio::test]
async fn a_gate_opened_for_another_store_cannot_dispatch_this_stores_lease() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("mock-response".to_owned()),
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("mock-response".to_owned()),
        },
    ])
    .await;
    // Reopen the runtime with a live proof minted from a different store.
    let other = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let other_plan = other
        .schema()
        .plan_migration_to_entities(
            "provider-call-other-store",
            "other AI store",
            AiSchemaModule.entities(),
        )
        .await
        .expect("other AI schema should plan");
    other
        .schema()
        .apply_migration(&other_plan, ApplyOptions::default())
        .await
        .expect("other AI schema should apply");
    let other_proof = crate::orm_runtime_recovery::open_test_epoch(&other).await;
    fixture.runtime.start_gate().close();
    fixture
        .runtime
        .start_gate()
        .open(&other_proof)
        .expect("the other store's proof is valid for its own store");
    assert!(fixture.runtime.start_gate().is_ready());
    assert_ne!(
        fixture.runtime.start_gate().epoch_id(),
        fixture.lease.recovery_epoch_id()
    );

    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    assert!(
        executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .is_err()
    );
    assert_eq!(fixture.mock.request_count(), 0);
}

#[tokio::test]
async fn successful_mock_turn_audits_egress_and_commits_authoritative_usage() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("mock-response".to_owned()),
        },
        ProviderEvent::TextDelta {
            text: "hello back".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 12,
            output_tokens: 3,
            cached_input_tokens: 2,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("mock-response".to_owned()),
        },
    ])
    .await;
    let live_sink = Arc::new(OrmAiLiveDeltaService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        Arc::new(SystemClock),
        AiLiveDeltaPersistenceLimits::new(4_096, Duration::seconds(30))
            .expect("test live persistence limits should validate"),
    ));
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    )
    .with_live_delta_sink(
        live_sink,
        AiLiveDeltaCoalescerLimits::new(std::time::Duration::from_millis(50), 4_096)
            .expect("test live coalescer limits should validate"),
    );
    let result = executor
        .execute(&fixture.lease, plan(&fixture))
        .await
        .expect("mock provider turn should succeed");
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(result.usage().input_tokens, 12);
    assert_eq!(result.usage().output_tokens, 3);
    assert_eq!(result.usage().cost_microunits, 42);
    assert_eq!(result.cached_input_tokens(), 2);
    assert_eq!(result.provider_response_id(), Some("mock-response"));
    assert_eq!(reservation_state(&fixture.database).await, "committed");

    let live_events = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiSessionEventRecord>()
                    .filter(AiSessionEventRecordWhereInput {
                        event_type: Some(graphql_orm::graphql::filters::StringFilter {
                            eq: Some("provider_live_delta".to_owned()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(4)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("live events should query");
    assert_eq!(live_events.len(), 1);
    assert_eq!(live_events[0].run_id, Some(fixture.lease.run_id().0));
    assert_eq!(
        live_events[0]
            .protected_payload
            .get("value")
            .and_then(|value| value.get("text"))
            .and_then(serde_json::Value::as_str),
        Some("hello back")
    );
    assert_eq!(
        live_events[0]
            .protected_payload
            .get("value")
            .and_then(|value| value.get("provisional"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    let session_service = OrmAiSessionService::new(
        fixture.database.clone(),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    );
    let live_page = session_service
        .session_event_page(&fixture.principal, fixture.lease.session_id(), 0, 10)
        .await
        .expect("authorized session window should open live content");
    assert_eq!(live_page.events.len(), 1);
    assert_eq!(live_page.events[0].event_type, "provider_live_delta");
    assert_eq!(
        live_page.events[0]
            .payload
            .0
            .get("text")
            .and_then(serde_json::Value::as_str),
        Some("hello back")
    );

    let audit_count = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiEgressEventRecord>()
                    .count()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("egress audit count should query");
    assert_eq!(audit_count, 1);
    let output_service = OrmAiProviderOutputService::new(
        fixture.run_service.clone(),
        Arc::new(Resolver(fixture.principal.clone())),
        Arc::new(AllowAccess),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(SystemClock),
        AiProviderOutputLimits::new(8, 16, 8, 64 * 1_024, Duration::seconds(30))
            .expect("test output limits should validate"),
    );
    let persisted = output_service
        .persist(&fixture.lease, &result)
        .await
        .expect("provider output should persist through the current fence");
    assert_eq!(
        persisted.block_count(),
        2,
        "text is split into bounded blocks"
    );
    let message = AiMessageRecord::find_by_id(&fixture.database, &persisted.message_id())
        .await
        .expect("assistant message lookup should succeed")
        .expect("assistant message should exist");
    assert_eq!(message.message_role, "assistant");
    assert_eq!(message.block_count, 2);
    assert_eq!(
        message
            .protected_preview
            .as_ref()
            .and_then(|value| value.get("value"))
            .and_then(serde_json::Value::as_str),
        Some("hello ba"),
        "new assistant previews use the canonical protected JSON string",
    );
    let messages = session_service
        .messages(
            &fixture.principal,
            fixture.lease.session_id(),
            KeysetConnectionInput {
                last: Some(20),
                ..Default::default()
            }
            .validate(20, 100)
            .expect("provider message page should validate"),
        )
        .await
        .expect("persisted provider output should round-trip through AiMessages");
    assert_eq!(
        messages
            .edges
            .iter()
            .find(|edge| edge.node.id == persisted.message_id())
            .expect("assistant message should be present")
            .node
            .preview,
        "hello ba",
    );
    assert!(matches!(
        fixture
            .run_service
            .finish(
                &fixture.lease,
                AiRunCompletion::new(AiRunState::Completed, "stale_completion", None, None,)
                    .expect("stale completion should validate"),
            )
            .await,
        Err(AiError::Conflict)
    ));
    fixture
        .run_service
        .finish(
            persisted.lease(),
            AiRunCompletion::new(
                AiRunState::Completed,
                "provider_completed",
                None,
                result.provider_response_id().map(str::to_owned),
            )
            .expect("test completion should validate"),
        )
        .await
        .expect("caller can terminally finish after handling the result");
}

#[tokio::test]
async fn completed_stateless_native_item_refusal_commits_usage_and_returns_exact_proof() {
    let fixture = fixture_with_provider(
        MockProvider::new(vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::Usage {
                input_tokens: 12,
                output_tokens: 3,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ])
        .with_stateless_native_item_rejection(),
    )
    .await;
    let mut provider_plan = plan(&fixture);
    provider_plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );

    assert!(matches!(
        executor.execute(&fixture.lease, provider_plan).await,
        Err(AiError::StatelessNativeItemRejected)
    ));
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}

#[tokio::test]
async fn stateless_native_item_refusal_with_an_answer_remains_uncertain() {
    let fixture = fixture_with_provider(
        MockProvider::new(vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::TextDelta {
                text: "an answer that must prevent clean retry".to_owned(),
            },
            ProviderEvent::Usage {
                input_tokens: 12,
                output_tokens: 3,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ])
        .with_stateless_native_item_rejection(),
    )
    .await;
    let mut provider_plan = plan(&fixture);
    provider_plan.request.continuation_mode = ModelContinuationMode::StatelessReplay;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );

    assert!(matches!(
        executor.execute(&fixture.lease, provider_plan).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn provider_failures_emit_only_the_closed_safe_category() {
    let fixture = fixture_with_provider(
        MockProvider::new(Vec::new())
            .with_stream_failure(AiProviderFailureCategory::ProtocolViolation),
    )
    .await;
    let diagnostics = Arc::new(RecordingFailureSink::default());
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    )
    .with_failure_diagnostic_sink(diagnostics.clone());

    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(
        diagnostics
            .0
            .lock()
            .expect("failure diagnostic test lock should remain available")
            .as_slice(),
        &[AiProviderFailureCategory::ProtocolViolation]
    );
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn possible_dispatch_failure_never_releases_the_reservation() {
    for category in [
        AiProviderFailureCategory::ExecutionLimit,
        AiProviderFailureCategory::ProviderRejection,
    ] {
        let fixture =
            fixture_with_provider(MockProvider::new(Vec::new()).with_stream_failure(category))
                .await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            fixture.audit.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
        );
        let error = executor
            .execute(&fixture.lease, plan(&fixture))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            AiError::ProviderFailed | AiError::ProviderExecutionLimit
        ));
        assert_eq!(reservation_state(&fixture.database).await, "uncertain");
    }
}

#[tokio::test]
async fn adapter_rejection_before_dispatch_releases_capacity_and_is_retryable() {
    let fixture = fixture_with_provider(
        MockProvider::new(Vec::new())
            .with_prepare_failure(AiProviderFailureCategory::ProviderRejection),
    )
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

    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::PreTransportProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
}

#[tokio::test]
async fn executor_marks_only_newly_bound_empty_provider_session_for_initial_turn() {
    let cursor = AiProviderSessionCursor::new("mock.thread", "new-empty-thread")
        .expect("test cursor should validate");
    let mock = MockProvider::new(vec![
        ProviderEvent::ResponseStarted { response_id: None },
        ProviderEvent::TextDelta {
            text: "initial retained output".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 8,
            output_tokens: 3,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted { response_id: None },
    ])
    .with_provider_session_cursor(cursor);
    let fixture = fixture_with_provider(mock).await;
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    let update = AiSessionRecord::compare_and_swap(
        &fixture.database,
        &session.id,
        session.row_version,
        AiSessionRecordWhereInput::default(),
        UpdateAiSessionRecordInput {
            message_head: Some(1),
            ..Default::default()
        },
    )
    .await
    .expect("session watermark update should succeed");
    assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: fixture.lease.input_message_id(),
            session_id: fixture.lease.session_id().0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("c".repeat(64)),
            run_id: Some(fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .expect("input message should insert");

    let provider_sessions = Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .expect("provider-session service should validate"),
    );
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAiCompatible,
        "mock-profile",
        "mock-model",
        "a".repeat(64),
        "mock-retained/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let session_plan = AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
        .expect("session plan should validate");
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).expect("provider limits should validate"),
    );
    let result = executor
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            plan(&fixture),
            session_plan,
            provider_sessions,
            None,
        )
        .await
        .expect("initial retained provider turn should succeed");
    assert!(result.provider_session_claim().is_some());
    assert_eq!(
        fixture.mock.provider_session_activations(),
        vec![AiProviderSessionActivation::NewlyBoundEmpty]
    );
}

#[tokio::test]
async fn retained_pre_transport_budget_denial_does_not_require_cursor_cleanup() {
    let cursor = AiProviderSessionCursor::new("mock.thread", "budget-denied-empty-thread")
        .expect("test cursor should validate");
    let fixture =
        fixture_with_provider(MockProvider::new(Vec::new()).with_provider_session_cursor(cursor))
            .await;
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    let update = AiSessionRecord::compare_and_swap(
        &fixture.database,
        &session.id,
        session.row_version,
        AiSessionRecordWhereInput::default(),
        UpdateAiSessionRecordInput {
            message_head: Some(1),
            ..Default::default()
        },
    )
    .await
    .expect("session watermark update should succeed");
    assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: fixture.lease.input_message_id(),
            session_id: fixture.lease.session_id().0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("c".repeat(64)),
            run_id: Some(fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .expect("input message should insert");
    let policy = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiBudgetPolicyRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("policy query should succeed")
        .into_iter()
        .next()
        .expect("the fixture seeds one budget policy");
    AiBudgetPolicyRecord::update_by_id(
        &fixture.database,
        &policy.id,
        UpdateAiBudgetPolicyRecordInput {
            maximum_input_tokens: Some(Some(10)),
            ..Default::default()
        },
    )
    .await
    .expect("policy ceiling should narrow below the planned estimate");

    let provider_sessions = Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .expect("provider-session service should validate"),
    );
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAiCompatible,
        "mock-profile",
        "mock-model",
        "a".repeat(64),
        "mock-retained/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).expect("provider limits should validate"),
    );

    let error = executor
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            plan(&fixture),
            AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
                .expect("session plan should validate"),
            provider_sessions,
            None,
        )
        .await
        .expect_err("the local budget denial must remain certain");

    assert!(matches!(error, AiError::PreTransportBudgetDenied));
    assert_eq!(fixture.mock.request_count(), 0);
    let bindings = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<crate::orm_provider_session::AiProviderSessionBindingRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("provider-session binding query should succeed");
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].state, AiProviderSessionState::Claimed.as_str());
    assert!(bindings[0].cleanup_reason_code.is_none());
}

#[tokio::test]
async fn retained_pre_transport_provider_failure_requires_cleanup_and_defers_safely() {
    let cursor = AiProviderSessionCursor::new("mock.thread", "rejected-empty-thread")
        .expect("test cursor should validate");
    let fixture = fixture_with_provider(
        MockProvider::new(Vec::new())
            .with_provider_session_cursor(cursor)
            .with_prepare_failure(AiProviderFailureCategory::ProviderRejection),
    )
    .await;
    let session = AiSessionRecord::find_by_id(&fixture.database, &fixture.lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    let update = AiSessionRecord::compare_and_swap(
        &fixture.database,
        &session.id,
        session.row_version,
        AiSessionRecordWhereInput::default(),
        UpdateAiSessionRecordInput {
            message_head: Some(1),
            ..Default::default()
        },
    )
    .await
    .expect("session watermark update should succeed");
    assert!(matches!(update, ConditionalUpdateOutcome::Updated(_)));
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: fixture.lease.input_message_id(),
            session_id: fixture.lease.session_id().0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("c".repeat(64)),
            run_id: Some(fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(OffsetDateTime::now_utc().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .expect("input message should insert");

    let provider_sessions = Arc::new(
        OrmAiProviderSessionService::new(
            fixture.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(SystemClock),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .expect("provider-session service should validate"),
    );
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAiCompatible,
        "mock-profile",
        "mock-model",
        "a".repeat(64),
        "mock-retained/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).expect("provider limits should validate"),
    );

    let error = executor
        .execute_with_provider_session(
            Arc::new(Mutex::new(fixture.lease.clone())),
            plan(&fixture),
            AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64))
                .expect("session plan should validate"),
            provider_sessions,
            None,
        )
        .await
        .expect_err("a proven pre-transport rejection should defer after cleanup fencing");

    assert!(matches!(error, AiError::ProviderSessionDeferred));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
    let bindings = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<crate::orm_provider_session::AiProviderSessionBindingRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("provider-session binding query should succeed");
    assert_eq!(bindings.len(), 1);
    assert_eq!(
        bindings[0].state,
        AiProviderSessionState::CleanupRequired.as_str()
    );
    assert_eq!(
        bindings[0].cleanup_reason_code.as_deref(),
        Some("provider_session_pre_transport_failure")
    );
}

#[tokio::test]
async fn rebind_fence_loss_discards_the_empty_session_and_defers_safely() {
    let cursor = AiProviderSessionCursor::new("mock.thread", "losing-rebind-thread")
        .expect("test cursor should validate");
    let fixture =
        fixture_with_provider(MockProvider::new(Vec::new()).with_provider_session_cursor(cursor))
            .await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAiCompatible,
        "mock-profile",
        "mock-model",
        "a".repeat(64),
        "mock-retained/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let transcript_fingerprint = "d".repeat(64);
    let now = OffsetDateTime::now_utc();
    let authorization = AiProviderSessionRebindAuthorization {
        binding_id: Uuid::new_v4(),
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        run_lease_generation: fixture.lease.lease_generation(),
        binding_row_version: 4,
        binding_claim_generation: 3,
        cleanup_generation: 2,
        provider_absence_observed_at: now,
        expires_at: now + Duration::minutes(1),
        principal_reference: fixture.lease.principal_reference().clone(),
        scope: fixture.scope.clone(),
        descriptor: descriptor.clone(),
        transcript_fingerprint: transcript_fingerprint.clone(),
        static_offering_reset: None,
    };
    let session_service: Arc<dyn AiProviderSessionService> = Arc::new(RejectingRebindService(
        std::sync::Mutex::new(Some(authorization)),
    ));
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).expect("provider limits should validate"),
    );

    assert!(matches!(
        executor
            .execute_with_provider_session(
                Arc::new(Mutex::new(fixture.lease.clone())),
                plan(&fixture),
                AiProviderSessionTurnPlan::new(descriptor, transcript_fingerprint)
                    .expect("session plan should validate"),
                session_service,
                None,
            )
            .await,
        Err(AiError::ProviderSessionDeferred)
    ));
    assert_eq!(fixture.mock.discarded_provider_session_count(), 1);
    assert_eq!(fixture.mock.request_count(), 0);
}

#[tokio::test]
async fn completed_builtins_are_counted_but_requested_unused_tools_are_not() {
    let completed_fixture = fixture(vec![
        ProviderEvent::BuiltinToolStarted {
            call_id: "web-call-1".to_owned(),
            kind: "web_search".to_owned(),
        },
        ProviderEvent::BuiltinToolCompleted {
            call_id: "web-call-1".to_owned(),
            result: serde_json::json!({"status": "completed"}),
        },
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("builtin-response".to_owned()),
        },
    ])
    .await;
    let completed_executor = AiProviderCallExecutor::new(
        completed_fixture.runtime.clone(),
        completed_fixture.budget_service.clone(),
        completed_fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate")
            .with_maximum_builtin_tool_calls(2)
            .expect("test tool limit should validate"),
    );
    let completed = completed_executor
        .execute(
            &completed_fixture.lease,
            web_search_plan(&completed_fixture, 2),
        )
        .await
        .expect("exact completed built-in pair should settle");
    assert_eq!(completed.usage().tool_units, 1);
    assert_eq!(completed.builtin_usage().web_search_calls(), 1);
    assert_eq!(completed.builtin_usage().total_calls(), 1);
    assert_eq!(
        reservation_state(&completed_fixture.database).await,
        "committed"
    );

    let unused_fixture = fixture(vec![
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("unused-builtin-response".to_owned()),
        },
    ])
    .await;
    let unused_executor = AiProviderCallExecutor::new(
        unused_fixture.runtime.clone(),
        unused_fixture.budget_service.clone(),
        unused_fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate")
            .with_maximum_builtin_tool_calls(2)
            .expect("test tool limit should validate"),
    );
    let unused = unused_executor
        .execute(&unused_fixture.lease, web_search_plan(&unused_fixture, 2))
        .await
        .expect("unused advertised built-in should not create usage");
    assert_eq!(unused.usage().tool_units, 0);
    assert_eq!(unused.builtin_usage().web_search_calls(), 0);
    assert_eq!(unused.builtin_usage().total_calls(), 0);
    assert_eq!(
        reservation_state(&unused_fixture.database).await,
        "committed"
    );
}

#[tokio::test]
async fn malformed_builtin_completion_keeps_the_reservation_uncertain() {
    let fixture = fixture(vec![
        ProviderEvent::BuiltinToolCompleted {
            call_id: "never-started".to_owned(),
            result: serde_json::json!({"status": "completed"}),
        },
        ProviderEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("malformed-builtin-response".to_owned()),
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
            .expect("test provider limits should validate")
            .with_maximum_builtin_tool_calls(2)
            .expect("test tool limit should validate"),
    );
    assert!(matches!(
        executor
            .execute(&fixture.lease, web_search_plan(&fixture, 2))
            .await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn live_delta_persistence_failure_keeps_provider_usage_uncertain() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("live-failure-response".to_owned()),
        },
        ProviderEvent::TextDelta {
            text: "must persist before delivery".to_owned(),
        },
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 2,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("live-failure-response".to_owned()),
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
    )
    .with_live_delta_sink(
        Arc::new(RejectLiveSink),
        AiLiveDeltaCoalescerLimits::default(),
    );

    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn fragmented_text_retention_preserves_content_and_settles_usage() {
    let fragment = "🙂\n\"";
    let mut events = vec![ProviderEvent::ResponseStarted {
        response_id: Some("fragmented-response".to_owned()),
    }];
    events.extend((0..6_000).map(|_| ProviderEvent::TextDelta {
        text: fragment.to_owned(),
    }));
    events.extend([
        ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 6_000,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("fragmented-response".to_owned()),
        },
    ]);
    let fixture = fixture(events).await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(4_096, 64 * 1_024, 8 * 1_024 * 1_024).unwrap(),
    );
    let result = executor
        .execute(&fixture.lease, plan(&fixture))
        .await
        .unwrap();
    let text: String = result
        .events()
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, fragment.repeat(6_000));
    assert!(result.events().len() < 10);
    assert_eq!(result.usage().output_tokens, 6_000);
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}

#[test]
fn stream_retention_preserves_order_and_serialized_bounds() {
    let limits = AiProviderCallLimits::new(64, 128, 8_192).unwrap();
    let mut events = Vec::new();
    let mut last_bytes = 0;
    let fragment = "🙂\n\"";
    for _ in 0..100 {
        let event = ProviderEvent::TextDelta {
            text: fragment.into(),
        };
        let bytes = serde_json::to_vec(&event).unwrap().len();
        retain_provider_event(&mut events, &mut last_bytes, &event, bytes, limits).unwrap();
        assert_eq!(
            last_bytes,
            serde_json::to_vec(events.last().unwrap()).unwrap().len()
        );
    }
    assert!(events.len() > 1);
    assert!(
        events
            .iter()
            .all(|e| serde_json::to_vec(e).unwrap().len() <= 128)
    );
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, fragment.repeat(100));
    let boundary = events.len();
    for event in [
        ProviderEvent::ReasoningSummaryDelta {
            text: "summary".into(),
        },
        ProviderEvent::ReasoningSummaryDelta {
            text: " continuation".into(),
        },
        ProviderEvent::TextDelta {
            text: "after summary".into(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "one".into(),
            delta: "{".into(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "one".into(),
            delta: "}".into(),
        },
        ProviderEvent::ToolArgumentsDelta {
            call_id: "two".into(),
            delta: "{}".into(),
        },
    ] {
        let bytes = serde_json::to_vec(&event).unwrap().len();
        retain_provider_event(&mut events, &mut last_bytes, &event, bytes, limits).unwrap();
    }
    assert_eq!(
        &events[boundary..],
        &[
            ProviderEvent::ReasoningSummaryDelta {
                text: "summary continuation".into()
            },
            ProviderEvent::TextDelta {
                text: "after summary".into()
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "one".into(),
                delta: "{}".into()
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "two".into(),
                delta: "{}".into()
            },
        ]
    );
    let one_event = AiProviderCallLimits::new(1, 128, 128).unwrap();
    let event = ProviderEvent::ResponseCompleted { response_id: None };
    let bytes = serde_json::to_vec(&event).unwrap().len();
    assert!(retain_provider_event(&mut events, &mut last_bytes, &event, bytes, one_event).is_err());
    let event = ProviderEvent::TextDelta {
        text: "x".repeat(129),
    };
    let bytes = serde_json::to_vec(&event).unwrap().len();
    assert!(retain_provider_event(&mut Vec::new(), &mut 0, &event, bytes, limits).is_err());
}

#[tokio::test]
async fn stream_retention_still_enforces_cumulative_incoming_bytes() {
    let fixture = fixture(
        (0..100)
            .map(|_| ProviderEvent::TextDelta { text: "x".into() })
            .collect(),
    )
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 128, 256).unwrap(),
    );
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn complete_provider_actual_usage_above_estimate_is_committed_in_full() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("actual-over-estimate".into()),
        },
        ProviderEvent::Usage {
            input_tokens: 29390,
            output_tokens: 3000,
            cached_input_tokens: 17152,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("actual-over-estimate".into()),
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    let result = executor
        .execute(&fixture.lease, plan(&fixture))
        .await
        .unwrap();
    assert_eq!(result.usage().input_tokens, 29390);
    assert_eq!(result.usage().output_tokens, 3000);
    assert_eq!(result.cached_input_tokens(), 17152);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}
#[tokio::test]
async fn metered_incomplete_provider_turn_still_requires_uncertain_recovery() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("metered-incomplete".into()),
        },
        ProviderEvent::Usage {
            input_tokens: 29390,
            output_tokens: 3000,
            cached_input_tokens: 17152,
        },
    ])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    );
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}
#[tokio::test]
async fn incomplete_provider_stream_leaves_budget_uncertain_for_recovery() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("ambiguous-response".to_owned()),
        },
        ProviderEvent::TextDelta {
            text: "partial".to_owned(),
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
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn tool_free_provider_plan_rejects_unoffered_application_tool_event() {
    let fixture = fixture(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("unoffered-tool-response".to_owned()),
        },
        ProviderEvent::ToolCallStarted {
            call_id: "unoffered-call".to_owned(),
            tool_id: "records.read".to_owned(),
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

    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}

#[tokio::test]
async fn invalid_plan_binding_fails_before_reservation_or_transport() {
    let fixture = fixture(Vec::new()).await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
    );
    let mut candidate = plan(&fixture);
    candidate.budget.session_id = AiSessionId(Uuid::new_v4());
    assert!(matches!(
        executor.execute(&fixture.lease, candidate).await,
        Err(AiError::PreTransportProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn local_preflight_refusals_release_before_reporting_no_dispatch() {
    type ErrorFactory = fn() -> AiError;
    let errors: [(ErrorFactory, &str); 13] = [
        (
            || AiError::InvalidConfiguration("fixture".into()),
            "pre_transport_provider_failed",
        ),
        (
            || AiError::InvalidInput("fixture".into()),
            "pre_transport_provider_failed",
        ),
        (|| AiError::NotFound, "pre_transport_provider_failed"),
        (|| AiError::Conflict, "pre_transport_provider_failed"),
        (|| AiError::Forbidden, "pre_transport_provider_failed"),
        (|| AiError::EgressDenied, "pre_transport_provider_failed"),
        (
            || AiError::ReauthorizationFailed,
            "pre_transport_provider_failed",
        ),
        (|| AiError::RuntimeNotReady, "pre_transport_provider_failed"),
        (
            || AiError::PersistenceFailed,
            "pre_transport_provider_failed",
        ),
        (
            || AiError::PreTransportToolSourceUnavailable,
            "pre_transport_tool_source_unavailable",
        ),
        (|| AiError::BudgetDenied, "pre_transport_budget_denied"),
        (|| AiError::ProviderFailed, "provider_failed"),
        (|| AiError::ToolExecutionFailed, "tool_execution_failed"),
    ];
    for (error, expected) in errors {
        let fixture = fixture(Vec::new()).await;
        let executor = AiProviderCallExecutor::new(
            fixture.runtime.clone(),
            fixture.budget_service.clone(),
            Arc::new(PreflightAuditFailure(error)),
            Arc::new(TestUsageAccounting),
            Arc::new(SystemClock),
            AiProviderCallLimits::new(64, 8_192, 64 * 1_024).unwrap(),
        );
        let result = executor.execute(&fixture.lease, plan(&fixture)).await;
        let returned = result.unwrap_err();
        assert_eq!(
            returned.classification(),
            expected,
            "{}",
            error().classification()
        );
        assert_eq!(fixture.mock.request_count(), 0);
        assert_eq!(reservation_state(&fixture.database).await, "released");
    }
}

#[tokio::test]
async fn failed_egress_audit_prevents_transport_and_releases_capacity() {
    let fixture = fixture(vec![ProviderEvent::Unknown {
        event_type: "must_not_run".to_owned(),
    }])
    .await;
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        Arc::new(FailAudit),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );
    assert!(matches!(
        executor.execute(&fixture.lease, plan(&fixture)).await,
        Err(AiError::PreTransportProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
}

#[tokio::test]
async fn attachment_plan_without_reopener_fails_before_transport_and_releases_capacity() {
    let fixture = fixture(vec![ProviderEvent::Unknown {
        event_type: "must_not_run".to_owned(),
    }])
    .await;
    let bytes = b"exact-provider-image".to_vec();
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    );

    assert!(matches!(
        executor
            .execute(&fixture.lease, attachment_plan(&fixture, &bytes))
            .await,
        Err(AiError::PreTransportProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
}

#[tokio::test]
async fn attachment_plan_reopens_exact_bytes_before_uncertain_transport_boundary() {
    let fixture = fixture(vec![
        ProviderEvent::Usage {
            input_tokens: 5,
            output_tokens: 1,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("attachment-response".to_owned()),
        },
    ])
    .await;
    let bytes: Arc<[u8]> = Arc::from(b"exact-provider-image".as_slice());
    let resolver_calls = Arc::new(AtomicUsize::new(0));
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(SystemClock),
        AiProviderCallLimits::new(64, 8_192, 64 * 1_024)
            .expect("test provider limits should validate"),
    )
    .with_attachment_resolver(
        Arc::new(ExactAttachmentResolver {
            bytes: bytes.clone(),
            calls: resolver_calls.clone(),
        }),
        AiProviderAttachmentResolutionLimits::default(),
    );

    let result = executor
        .execute(&fixture.lease, attachment_plan(&fixture, &bytes))
        .await
        .expect("exact attachment provider turn should complete");
    assert_eq!(result.provider_response_id(), Some("attachment-response"));
    assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(reservation_state(&fixture.database).await, "committed");
}
