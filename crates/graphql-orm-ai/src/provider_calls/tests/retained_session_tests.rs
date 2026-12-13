//! Provider-retained session binding, cleanup and parking.

use super::*;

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

#[test]
fn parked_wait_request_is_opaque_exact_and_provider_retained_only() {
    let principal = AuthPrincipal::from(
        AuthUser::new("parked-wait-owner".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    );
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
