use super::*;

#[cfg(feature = "provider-openai-core")]
pub(super) fn background_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec!["Return a bounded background test response".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "hello in the background".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let budget = AiBudgetReservationRequest {
        scope: fixture.scope.clone(),
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        lease_generation: fixture.lease.lease_generation(),
        provider_kind: ProviderKind::OpenAi,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test-pricing-v1".to_owned(),
        estimate: AiBudgetAmounts {
            input_tokens: 100,
            output_tokens: 100,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 100,
            runs: 1,
        },
        idempotency_key: format!("provider-background:{}:1", fixture.lease.attempt_id()),
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(2),
    };
    let manifest = AiEgressManifest {
        provider_profile_id: "mock-profile".to_owned(),
        provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local-mock".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope: fixture.scope.clone(),
        session_id: Some(fixture.lease.session_id()),
        run_id: Some(fixture.lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "message_block".to_owned(),
            reference: "background-test-source".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test_background_inference".to_owned(),
        retention: AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    };
    AiProviderCallPlan::new(
        ProviderKind::OpenAi,
        request,
        budget,
        vec![manifest],
        "provider-background-test",
    )
    .expect("background provider plan should validate")
}

#[cfg(feature = "provider-openai-core")]
pub(super) struct BackgroundReconciliationFixture {
    pub(super) fixture: Fixture,
    pub(super) accepted: AiOpenAiBackgroundSubmission,
    pub(super) clock: FixedClock,
    pub(super) service: OrmAiOpenAiBackgroundReconciliationService,
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
) -> BackgroundReconciliationFixture {
    background_reconciliation_fixture_with_access(windows, limits, Arc::new(AllowAccess)).await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_access(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    access_policy: Arc<dyn AiAccessPolicy>,
) -> BackgroundReconciliationFixture {
    background_reconciliation_fixture_with_observation(
        windows,
        limits,
        access_policy,
        ProviderBackgroundObservation::new(ProviderBackgroundStatus::Queued, Vec::new(), None)
            .expect("queued observation should validate"),
    )
    .await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_observation(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    access_policy: Arc<dyn AiAccessPolicy>,
    observation: ProviderBackgroundObservation,
) -> BackgroundReconciliationFixture {
    let provider_created_at = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            streaming: true,
            structured_output: true,
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission(
            "resp_background_reconciliation_1",
            "queued",
            provider_created_at,
        )
        .with_background_observation(observation);
    background_reconciliation_fixture_with_mock(windows, limits, access_policy, mock).await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_retrieval_failure(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    failure: MockBackgroundRetrievalFailure,
) -> BackgroundReconciliationFixture {
    let provider_created_at = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            streaming: true,
            structured_output: true,
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission(
            "resp_background_reconciliation_1",
            "queued",
            provider_created_at,
        )
        .with_background_retrieval_failure(failure);
    background_reconciliation_fixture_with_mock(windows, limits, Arc::new(AllowAccess), mock).await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_mock(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    access_policy: Arc<dyn AiAccessPolicy>,
    mock: MockProvider,
) -> BackgroundReconciliationFixture {
    let fixture = fixture_with_provider_and_access(mock, access_policy).await;
    let submission_service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    )
    .with_reconciliation_windows(windows);
    let accepted = submission_service
        .submit(&fixture.lease, background_plan(&fixture))
        .await
        .expect("background submission should be accepted");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &fixture.database,
        &accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("accepted submission should exist");
    let now = OffsetDateTime::from_unix_timestamp(
        submission
            .submitted_at
            .expect("accepted submission should record local time"),
    )
    .expect("accepted submission time should be valid");
    let clock = FixedClock::new(now);
    let service = OrmAiOpenAiBackgroundReconciliationService::new(
        fixture.database.clone(),
        Arc::new(clock.clone()),
        limits,
    )
    .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
    BackgroundReconciliationFixture {
        fixture,
        accepted,
        clock,
        service,
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn insert_background_receipt(
    test: &BackgroundReconciliationFixture,
    provider_profile_id: &str,
    provider_event_id: &str,
    provider_event_kind: &str,
    provider_response_id: &str,
) -> AiProviderWebhookReceiptRecordKey {
    let (receipt_key, id) =
        crate::providers::webhook_receipt_identity(provider_profile_id, provider_event_id);
    let key = AiProviderWebhookReceiptRecordKey {
        id,
        provider_kind: "openai".to_owned(),
    };
    let create_key = key.clone();
    let provider_profile_id = provider_profile_id.to_owned();
    let provider_event_id = provider_event_id.to_owned();
    let provider_event_kind = provider_event_kind.to_owned();
    let provider_response_id = provider_response_id.to_owned();
    let now = test.clock.now().unix_timestamp();
    // Intake writes receipts through the worker grant; the service's
    // public handle deliberately does not carry it.
    crate::orm_webhooks::with_provider_webhook_receipt_policy(
        test.service.database().clone(),
        crate::AiTrustedWorkerEntityFallback::Deny,
    )
    .transaction(TransactionMode::StateMachine, move |tx| {
        Box::pin(async move {
            tx.insert::<AiProviderWebhookReceiptRecord>(CreateAiProviderWebhookReceiptRecordInput {
                id: create_key.id,
                receipt_key,
                provider_kind: create_key.provider_kind,
                provider_profile_id,
                provider_event_id,
                provider_event_kind,
                provider_created_at: now,
                provider_response_id: Some(provider_response_id),
                run_id: None,
                attempt_id: None,
                signature_verified: true,
                state: "pending_reconciliation".to_owned(),
                safe_error_code: None,
                received_at: now,
                processed_at: None,
            })
            .await
            .map(|_| ())
            .map_err(OrmPublicError::from)
        })
    })
    .await
    .expect("verified background receipt should insert");
    key
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_submission_binds_one_call_and_parks_run_without_a_lease() {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            streaming: true,
            structured_output: true,
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission("resp_background_orm_1", "queued", now);
    let fixture = fixture_with_provider(mock).await;
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    );

    let accepted = service
        .submit(&fixture.lease, background_plan(&fixture))
        .await
        .expect("exact background submission should be accepted");
    assert_eq!(fixture.mock.request_count(), 1);
    assert_eq!(accepted.run_id(), fixture.lease.run_id());
    assert_eq!(accepted.attempt_id(), fixture.lease.attempt_id());
    assert_eq!(
        accepted.lease_generation(),
        fixture.lease.lease_generation()
    );
    assert_eq!(accepted.provider_profile_id(), "mock-profile");
    assert_eq!(accepted.maximum_output_tokens(), 100);
    assert!(!accepted.provider_store());
    assert_eq!(accepted.provider_response_id(), "resp_background_orm_1");
    assert_eq!(accepted.provider_status(), "queued");

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &fixture.database,
        &accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.run_id, fixture.lease.run_id().0);
    assert_eq!(submission.attempt_id, fixture.lease.attempt_id());
    assert_eq!(
        submission.lease_generation,
        fixture.lease.lease_generation()
    );
    assert_eq!(submission.provider_kind, "openai");
    assert_eq!(submission.provider_profile_id, "mock-profile");
    assert_eq!(submission.provider_model, "mock-model");
    assert_eq!(submission.maximum_output_tokens, 100);
    assert_eq!(submission.provider_store, Some(false));
    assert_eq!(submission.state, "waiting_provider");
    assert_eq!(
        submission.provider_response_id.as_deref(),
        Some("resp_background_orm_1")
    );
    assert_eq!(submission.provider_status.as_deref(), Some("queued"));
    assert_eq!(submission.provider_created_at, Some(now));
    assert!(submission.submitted_at.is_some());
    assert!(submission.reconciliation_owner.is_none());
    assert_eq!(submission.reconciliation_generation, 0);
    assert!(submission.reconciliation_lease_expires_at.is_none());
    assert_eq!(
        submission.reconciliation_next_attempt_at,
        submission.submitted_at
    );
    assert_eq!(submission.reconciliation_retry_count, 0);
    assert!(
        submission
            .reconciliation_deadline
            .is_some_and(|deadline| deadline > submission.submitted_at.unwrap_or(i64::MAX))
    );
    assert!(submission.reconciled_at.is_none());
    assert!(submission.retrieval_egress_decision_id.is_none());
    assert!(submission.terminal_message_id.is_none());
    assert_eq!(submission.row_version, 1);

    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::WaitingProvider.as_str());
    assert_eq!(run.attempt_id, Some(fixture.lease.attempt_id()));
    assert_eq!(run.lease_generation, fixture.lease.lease_generation());
    assert!(run.lease_owner.is_none());
    assert!(run.lease_expires_at.is_none());
    assert!(run.lease_heartbeat_at.is_none());

    let reservation = AiBudgetReservationRecord::find_by_id(
        &fixture.database,
        &accepted.budget_reservation_id().0,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should exist");
    assert_eq!(reservation.state, "uncertain");
    assert!(reservation.reconciled_at.is_some());
    assert!(reservation.actual_input_tokens.is_none());
    assert!(reservation.actual_output_tokens.is_none());

    let audit_actions = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .fetch_all()
                    .await
                    .map(|rows| {
                        rows.into_iter()
                            .filter(|row| row.resource_kind == "ai_provider_background_submission")
                            .map(|row| row.action)
                            .collect::<Vec<_>>()
                    })
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("background audit events should query");
    assert_eq!(audit_actions.len(), 2);
    assert!(
        audit_actions
            .iter()
            .any(|action| action == "prepare_provider_background_submission")
    );
    assert!(
        audit_actions
            .iter()
            .any(|action| action == "accept_provider_background_submission")
    );

    let debug = format!("{accepted:?}");
    assert!(!debug.contains("resp_background_orm_1"));
    assert!(!debug.contains("mock-profile"));
    assert!(!debug.contains(&fixture.lease.run_id().0.to_string()));

    assert!(
        service
            .submit(&fixture.lease, background_plan(&fixture))
            .await
            .is_err()
    );
    assert_eq!(fixture.mock.request_count(), 1);
}

#[cfg(feature = "provider-openai-core")]
#[test]
fn background_reconciliation_worker_limits_are_strictly_bounded() {
    assert_eq!(
        AiOpenAiBackgroundReconciliationLimits::default(),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(1),
            Duration::minutes(5),
            64,
            16,
            8,
        )
        .expect("default worker limits should validate")
    );
    assert!(
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(5),
            Duration::hours(1),
            256,
            100,
            16,
        )
        .is_ok()
    );
    for invalid in [
        AiOpenAiBackgroundReconciliationLimits::new(Duration::ZERO, Duration::minutes(1), 1, 1, 1),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(5) + Duration::SECOND,
            Duration::minutes(1),
            1,
            1,
            1,
        ),
        AiOpenAiBackgroundReconciliationLimits::new(Duration::minutes(1), Duration::ZERO, 1, 1, 1),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(1),
            Duration::hours(1) + Duration::SECOND,
            1,
            1,
            1,
        ),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(1),
            Duration::minutes(1),
            0,
            1,
            1,
        ),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(1),
            Duration::minutes(1),
            257,
            1,
            1,
        ),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(1),
            Duration::minutes(1),
            1,
            101,
            1,
        ),
        AiOpenAiBackgroundReconciliationLimits::new(
            Duration::minutes(1),
            Duration::minutes(1),
            1,
            1,
            17,
        ),
    ] {
        assert!(matches!(invalid, Err(AiError::InvalidConfiguration(_))));
    }
}

#[cfg(feature = "provider-openai-core")]
#[test]
fn background_retrieval_route_and_limits_are_strictly_bounded() {
    assert_eq!(
        AiOpenAiBackgroundRetrievalLimits::default(),
        AiOpenAiBackgroundRetrievalLimits::new(
            64 * 1024 * 1024,
            64 * 1024 * 1024,
            4_096,
            4_096,
            Duration::seconds(30),
            Duration::minutes(5),
        )
        .expect("default retrieval limits should validate")
    );
    for invalid in [
        AiOpenAiBackgroundRetrievalLimits::new(0, 1, 1, 1, Duration::SECOND, Duration::SECOND),
        AiOpenAiBackgroundRetrievalLimits::new(1, 2, 1, 1, Duration::SECOND, Duration::SECOND),
        AiOpenAiBackgroundRetrievalLimits::new(1, 1, 0, 1, Duration::SECOND, Duration::SECOND),
        AiOpenAiBackgroundRetrievalLimits::new(1, 1, 1, 4_097, Duration::SECOND, Duration::SECOND),
        AiOpenAiBackgroundRetrievalLimits::new(1, 1, 1, 1, Duration::ZERO, Duration::SECOND),
        AiOpenAiBackgroundRetrievalLimits::new(
            1,
            1,
            1,
            1,
            Duration::SECOND,
            Duration::hours(1) + Duration::SECOND,
        ),
    ] {
        assert!(matches!(invalid, Err(AiError::InvalidConfiguration(_))));
    }
    assert!(
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1").is_ok()
    );
    assert!(matches!(
        AiOpenAiBackgroundRetrievalRoute::new("", "local-mock", "retrieval-v1"),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn concurrent_reconcilers_receive_one_exact_fenced_claim() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let (first, second) = tokio::join!(
        test.service.claim_next("reconciler-a"),
        test.service.claim_next("reconciler-b"),
    );
    let first = first.expect("first claim attempt should not fail");
    let second = second.expect("second claim attempt should not fail");
    let claims = [first, second].into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(claims.len(), 1, "only one reconciliation fence may win");
    let claim = &claims[0];
    assert_eq!(claim.submission_id(), test.accepted.submission_id());
    assert_eq!(claim.run_id(), test.fixture.lease.run_id());
    assert_eq!(claim.attempt_id(), test.fixture.lease.attempt_id());
    assert_eq!(
        claim.original_lease_generation(),
        test.fixture.lease.lease_generation()
    );
    assert_eq!(claim.reconciliation_generation(), 1);
    assert_eq!(claim.retry_count(), 0);

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "reconciling");
    assert_eq!(
        submission.reconciliation_owner.as_deref(),
        Some(claim.worker_id())
    );
    assert_eq!(submission.reconciliation_generation, 1);
    assert_eq!(
        submission.reconciliation_lease_expires_at,
        Some(claim.reconciliation_lease_expires_at().unix_timestamp())
    );
    assert_eq!(
        submission.reconciliation_next_attempt_at,
        submission.reconciliation_lease_expires_at
    );

    let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::WaitingProvider.as_str());
    assert_eq!(run.attempt_id, Some(test.fixture.lease.attempt_id()));
    assert!(run.lease_owner.is_none());

    let debug = format!("{claim:?}");
    assert!(!debug.contains("resp_background_reconciliation_1"));
    assert!(!debug.contains("mock-profile"));
    assert!(!debug.contains(&test.fixture.lease.run_id().0.to_string()));
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn reconciliation_claim_matches_only_the_exact_verified_receipt() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let wrong_profile = insert_background_receipt(
        &test,
        "other-profile",
        "evt_wrong_profile",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    let wrong_response = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_wrong_response",
        "response_completed",
        "resp_other_background",
    )
    .await;
    let exact = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_exact_background",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;

    let claim = test
        .service
        .claim_next("reconciler-receipt")
        .await
        .expect("receipt-backed claim should not fail")
        .expect("accepted submission should be eligible");
    let exact_receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &exact)
        .await
        .expect("exact receipt should query")
        .expect("exact receipt should exist");
    assert_eq!(exact_receipt.state, "matched_pending");
    assert_eq!(exact_receipt.run_id, Some(claim.run_id().0));
    assert_eq!(exact_receipt.attempt_id, Some(claim.attempt_id()));
    for key in [wrong_profile, wrong_response] {
        let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &key)
            .await
            .expect("mismatched receipt should query")
            .expect("mismatched receipt should exist");
        assert_eq!(receipt.state, "pending_reconciliation");
        assert!(receipt.run_id.is_none());
        assert!(receipt.attempt_id.is_none());
    }
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn reclaim_retains_one_match_and_leaves_duplicate_receipts_pending() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let first = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_first_terminal",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    let initial = test
        .service
        .claim_next("reconciler-first-receipt")
        .await
        .expect("initial claim should not fail")
        .expect("accepted submission should be eligible");
    let duplicate = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_duplicate_terminal",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    test.clock.advance_seconds(61);
    let replacement = test
        .service
        .claim_next("reconciler-receipt-reclaim")
        .await
        .expect("expired claim should be reclaimable")
        .expect("replacement claim should exist");
    assert_eq!(
        replacement.reconciliation_generation(),
        initial.reconciliation_generation() + 1
    );
    let first = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &first)
        .await
        .expect("first receipt should query")
        .expect("first receipt should exist");
    assert_eq!(first.state, "matched_pending");
    assert_eq!(first.run_id, Some(replacement.run_id().0));
    let duplicate = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &duplicate)
        .await
        .expect("duplicate receipt should query")
        .expect("duplicate receipt should exist");
    assert_eq!(duplicate.state, "pending_reconciliation");
    assert!(duplicate.run_id.is_none());
    assert!(duplicate.attempt_id.is_none());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_retrieval_binds_current_egress_before_provider_io_and_reclaims_after_expiry() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-retrieval")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let route = AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
        .expect("retrieval route should validate");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        route,
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let observation = retrieval
        .retrieve(&claim)
        .await
        .expect("current exact retrieval should succeed");
    assert_eq!(observation.status(), ProviderBackgroundStatus::Queued);
    assert!(observation.events().is_empty());
    assert!(observation.usage().is_none());
    assert_eq!(observation.reconciliation_generation(), 1);
    assert_eq!(test.fixture.mock.request_count(), 2);

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    let retrieval_decision_id = submission
        .retrieval_egress_decision_id
        .expect("retrieval allow should be bound before provider I/O");
    assert_eq!(submission.state, "reconciling");
    assert_eq!(submission.reconciliation_generation, 1);
    let egress = test
        .fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiEgressEventRecord>()
                    .filter(AiEgressEventRecordWhereInput {
                        id: Some(UuidFilter {
                            eq: Some(retrieval_decision_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("retrieval egress audit should query");
    let [egress] = egress.as_slice() else {
        panic!("exactly one retrieval egress event should exist");
    };
    assert_eq!(egress.outcome, "allow");
    assert_eq!(egress.capability, "model_inference");
    assert_eq!(egress.destination, "local-mock");
    assert_eq!(egress.estimated_tokens, 0);
    assert!(matches!(
        test.service
            .release_before_retrieval(&claim, Duration::seconds(5))
            .await,
        Err(AiError::Conflict)
    ));

    test.clock.advance_seconds(61);
    let replacement = test
        .service
        .claim_next("reconciler-retrieval-replacement")
        .await
        .expect("expired retrieval claim should not fail")
        .expect("expired retrieval claim should be reclaimable");
    assert_eq!(replacement.reconciliation_generation(), 2);
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert!(submission.retrieval_egress_decision_id.is_none());
    assert!(!format!("{observation:?}").contains("resp_background_reconciliation_1"));
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn nonterminal_retrieval_releases_with_bounded_backoff() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let receipt = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_nonterminal_hint",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-nonterminal")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let observation = retrieval
        .retrieve(&claim)
        .await
        .expect("queued response should retrieve");
    test.service
        .release_nonterminal(&observation)
        .await
        .expect("nonterminal observation should release");

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "waiting_provider");
    assert_eq!(submission.provider_status.as_deref(), Some("queued"));
    assert_eq!(submission.reconciliation_retry_count, 1);
    assert_eq!(
        submission.reconciliation_next_attempt_at,
        Some(test.clock.now().unix_timestamp() + 1)
    );
    assert!(submission.reconciliation_owner.is_none());
    assert!(submission.reconciliation_lease_expires_at.is_none());
    assert!(submission.retrieval_egress_decision_id.is_none());
    let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
        .await
        .expect("matched receipt should query")
        .expect("matched receipt should exist");
    assert_eq!(receipt.state, "matched_pending");
    assert!(
        test.service
            .claim_next("reconciler-too-early")
            .await
            .expect("early claim scan should succeed")
            .is_none()
    );
    test.clock.advance_seconds(1);
    let replacement = test
        .service
        .claim_next("reconciler-after-backoff")
        .await
        .expect("scheduled claim should not fail")
        .expect("submission should be eligible after backoff");
    assert_eq!(replacement.retry_count(), 1);
    assert_eq!(
        replacement.reconciliation_generation(),
        claim.reconciliation_generation() + 1
    );
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn retryable_retrieval_failure_releases_exact_generation_with_backoff() {
    let test = background_reconciliation_fixture_with_retrieval_failure(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        MockBackgroundRetrievalFailure::Unavailable,
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-unavailable")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let attempt = retrieval
        .retrieve_classified(&claim)
        .await
        .expect("pre-transport retrieval validation should succeed");
    let failure = match attempt {
        AiOpenAiBackgroundRetrievalAttempt::Retryable(failure) => failure,
        other => panic!("unexpected classified retrieval: {other:?}"),
    };
    assert_eq!(
        failure.safe_error_code(),
        "provider_response_retrieval_unavailable"
    );
    assert!(!format!("{failure:?}").contains(test.accepted.provider_response_id()));
    test.service
        .handle_retrieval_failure(&failure)
        .await
        .expect("retryable transport failure should release");

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "waiting_provider");
    assert_eq!(submission.reconciliation_retry_count, 1);
    assert_eq!(
        submission.reconciliation_next_attempt_at,
        Some(test.clock.now().unix_timestamp() + 1)
    );
    assert!(submission.reconciliation_owner.is_none());
    assert!(submission.reconciliation_lease_expires_at.is_none());
    assert!(submission.retrieval_egress_decision_id.is_none());
    let budget = AiBudgetReservationRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.budget_reservation_id().0,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should exist");
    assert_eq!(budget.state, "uncertain");
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn nonretryable_retrieval_failure_closes_for_recovery() {
    let test = background_reconciliation_fixture_with_retrieval_failure(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        MockBackgroundRetrievalFailure::CredentialUnavailable,
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-credential-failure")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let attempt = retrieval
        .retrieve_classified(&claim)
        .await
        .expect("pre-transport retrieval validation should succeed");
    let failure = match attempt {
        AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(failure) => failure,
        other => panic!("unexpected classified retrieval: {other:?}"),
    };
    assert_eq!(
        failure.safe_error_code(),
        "provider_response_credential_unavailable"
    );
    test.service
        .handle_retrieval_failure(&failure)
        .await
        .expect("credential failure should close for recovery");

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "recovery_required");
    assert_eq!(
        submission.safe_error_code.as_deref(),
        Some("provider_response_credential_unavailable")
    );
    assert!(submission.retrieval_egress_decision_id.is_some());
    let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        run.error_code.as_deref(),
        Some("provider_response_credential_unavailable")
    );
    let budget = AiBudgetReservationRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.budget_reservation_id().0,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should exist");
    assert_eq!(budget.state, "uncertain");
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn retrieval_failure_classification_covers_rate_limit_and_rejection() {
    for (provider_failure, expected_code, retryable) in [
        (
            MockBackgroundRetrievalFailure::RateLimited,
            "provider_response_retrieval_rate_limited",
            true,
        ),
        (
            MockBackgroundRetrievalFailure::Rejected,
            "provider_response_retrieval_rejected",
            false,
        ),
    ] {
        let test = background_reconciliation_fixture_with_retrieval_failure(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            provider_failure,
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-classification")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
            test.fixture.database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        );
        let attempt = retrieval
            .retrieve_classified(&claim)
            .await
            .expect("pre-transport retrieval validation should succeed");
        let failure = match (attempt, retryable) {
            (AiOpenAiBackgroundRetrievalAttempt::Retryable(failure), true)
            | (AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(failure), false) => failure,
            (other, _) => panic!("unexpected classified retrieval: {other:?}"),
        };
        assert_eq!(failure.safe_error_code(), expected_code);
        assert!(!format!("{failure:?}").contains(test.accepted.provider_response_id()));
    }
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_terminal_commit_refuses_a_closed_epoch() {
    let test = background_reconciliation_fixture_with_observation(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        Arc::new(AllowAccess),
        ProviderBackgroundObservation::new(
            ProviderBackgroundStatus::Completed,
            vec![ProviderEvent::TextDelta {
                text: "terminal background output".to_owned(),
            }],
            Some(ProviderBackgroundUsage::new(12, 5, 3)),
        )
        .expect("terminal observation should validate"),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-closed-epoch")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let observation = retrieval
        .retrieve(&claim)
        .await
        .expect("terminal response should retrieve");
    let terminal = OrmAiOpenAiBackgroundTerminalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(test.clock.clone()),
        AiProviderOutputLimits::default(),
        Duration::minutes(5),
    )
    .expect("terminal service limits should validate")
    .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);

    // The gate stays open in memory; only the store's epoch closes.
    crate::orm_runtime_recovery::close_test_epoch(&test.fixture.database).await;
    assert!(test.fixture.runtime.start_gate().is_ready());
    assert!(matches!(
        terminal.commit(&observation).await,
        Err(AiError::RuntimeNotReady)
    ));
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_ne!(submission.state, "completed");
    assert!(submission.reconciled_at.is_none());
    assert!(matches!(
        test.service.heartbeat(&claim).await,
        Err(AiError::RuntimeNotReady)
    ));
}

/// A default-built terminal service on a database without an entity
/// policy refuses to commit and leaves nothing behind: the same
/// observation still commits in full once the host opts in.
#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn default_terminal_service_without_host_policy_fails_closed() {
    let test = background_reconciliation_fixture_with_observation(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        Arc::new(AllowAccess),
        ProviderBackgroundObservation::new(
            ProviderBackgroundStatus::Completed,
            vec![ProviderEvent::TextDelta {
                text: "terminal background output".to_owned(),
            }],
            Some(ProviderBackgroundUsage::new(12, 5, 3)),
        )
        .expect("terminal observation should validate"),
    )
    .await;
    assert!(test.fixture.database.entity_policy().is_none());
    insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_000_terminal_closed",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-terminal-closed")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let observation = retrieval
        .retrieve(&claim)
        .await
        .expect("terminal response should retrieve");
    let terminal = OrmAiOpenAiBackgroundTerminalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(test.clock.clone()),
        AiProviderOutputLimits::default(),
        Duration::minutes(5),
    )
    .expect("terminal service limits should validate");
    terminal
        .commit(&observation)
        .await
        .expect_err("commit must fail without a host policy or opt-in");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_ne!(submission.state, "completed");
    assert!(submission.reconciled_at.is_none());
    let outcome = terminal
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository)
        .commit(&observation)
        .await
        .expect("the opted-in service should commit");
    assert!(
        matches!(outcome, AiOpenAiBackgroundTerminalOutcome::Completed { .. }),
        "{outcome:?}"
    );
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn terminal_completion_commits_one_protected_exactly_once_graph() {
    let usage = ProviderBackgroundUsage::new(12, 5, 3);
    let test = background_reconciliation_fixture_with_observation(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        Arc::new(AllowAccess),
        ProviderBackgroundObservation::new(
            ProviderBackgroundStatus::Completed,
            vec![ProviderEvent::TextDelta {
                text: "terminal background output".to_owned(),
            }],
            Some(usage),
        )
        .expect("terminal observation should validate"),
    )
    .await;
    let receipt = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_000_terminal_completion",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    let duplicate_receipt = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_999_terminal_duplicate",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-terminal")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let observation = retrieval
        .retrieve(&claim)
        .await
        .expect("terminal response should retrieve");
    let terminal = OrmAiOpenAiBackgroundTerminalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(test.clock.clone()),
        AiProviderOutputLimits::default(),
        Duration::minutes(5),
    )
    .expect("terminal service limits should validate")
    .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
    let outcome = terminal
        .commit(&observation)
        .await
        .expect("terminal graph should commit");
    let message_id = match outcome {
        AiOpenAiBackgroundTerminalOutcome::Completed { message_id } => message_id,
        other => panic!("unexpected terminal outcome: {other:?}"),
    };
    assert_eq!(
        terminal
            .commit(&observation)
            .await
            .expect("exact terminal retry should validate"),
        AiOpenAiBackgroundTerminalOutcome::AlreadyReconciled
    );

    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "completed");
    assert_eq!(submission.provider_status.as_deref(), Some("completed"));
    assert_eq!(submission.terminal_message_id, Some(message_id));
    assert!(submission.reconciled_at.is_some());
    let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::Completed.as_str());
    assert_eq!(run.latest_checkpoint_id, Some(message_id));
    let (terminal_events, terminal_inbox_events) = test
        .fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let events = tx
                    .query::<AiSessionEventRecord>()
                    .limit(16)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let inbox = tx
                    .query::<AiInboxEventRecord>()
                    .limit(16)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((
                    events
                        .into_iter()
                        .filter(|event| event.event_type == "run_completed")
                        .collect::<Vec<_>>(),
                    inbox
                        .into_iter()
                        .filter(|event| event.event_type == "run_completed")
                        .collect::<Vec<_>>(),
                ))
            })
        })
        .await
        .expect("terminal events should query");
    assert_eq!(terminal_events.len(), 1);
    assert_eq!(terminal_events[0].run_id, Some(run.id));
    assert_eq!(terminal_inbox_events.len(), 1);
    assert_eq!(terminal_inbox_events[0].session_id, Some(run.session_id));
    let budget = AiBudgetReservationRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.budget_reservation_id().0,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should exist");
    assert_eq!(budget.state, "committed");
    assert_eq!(budget.actual_input_tokens, Some(12));
    assert_eq!(budget.actual_cached_input_tokens, Some(3));
    assert_eq!(budget.actual_output_tokens, Some(5));
    assert_eq!(budget.actual_runs, Some(1));
    let message = AiMessageRecord::find_by_id(&test.fixture.database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("assistant message should exist");
    assert_eq!(message.message_role, "assistant");
    assert_eq!(message.completion_state, "complete");
    assert_eq!(message.block_count, 1);
    let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
        .await
        .expect("receipt should query")
        .expect("receipt should exist");
    assert!(
        matches!(receipt.state.as_str(), "processed" | "duplicate_terminal"),
        "one exact receipt is primary and the other is a duplicate"
    );
    assert!(receipt.processed_at.is_some());
    let duplicate =
        AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &duplicate_receipt)
            .await
            .expect("duplicate receipt should query")
            .expect("duplicate receipt should exist");
    assert!(
        matches!(duplicate.state.as_str(), "processed" | "duplicate_terminal"),
        "one exact receipt is primary and the other is a duplicate"
    );
    assert_ne!(receipt.state, duplicate.state);
    assert_eq!(duplicate.run_id, Some(test.fixture.lease.run_id().0));
    assert_eq!(duplicate.attempt_id, Some(test.fixture.lease.attempt_id()));
    assert_eq!(test.fixture.mock.request_count(), 2);
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn conflicting_matched_terminal_receipt_closes_without_budget_release() {
    let test = background_reconciliation_fixture_with_observation(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        Arc::new(AllowAccess),
        ProviderBackgroundObservation::new(
            ProviderBackgroundStatus::Completed,
            vec![ProviderEvent::TextDelta {
                text: "must not persist".to_owned(),
            }],
            Some(ProviderBackgroundUsage::new(4, 2, 0)),
        )
        .expect("terminal observation should validate"),
    )
    .await;
    let receipt = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_conflicting_terminal",
        "response_failed",
        test.accepted.provider_response_id(),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-conflicting-receipt")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
            .expect("retrieval route should validate"),
        AiOpenAiBackgroundRetrievalLimits::default(),
    );
    let observation = retrieval
        .retrieve(&claim)
        .await
        .expect("authoritative response should retrieve");
    let terminal = OrmAiOpenAiBackgroundTerminalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(test.clock.clone()),
        AiProviderOutputLimits::default(),
        Duration::minutes(5),
    )
    .expect("terminal service limits should validate")
    .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
    assert_eq!(
        terminal
            .commit(&observation)
            .await
            .expect("receipt conflict should close deterministically"),
        AiOpenAiBackgroundTerminalOutcome::RecoveryRequired
    );
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "recovery_required");
    assert_eq!(
        submission.safe_error_code.as_deref(),
        Some("provider_terminal_receipt_conflict")
    );
    assert!(submission.terminal_message_id.is_none());
    let budget = AiBudgetReservationRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.budget_reservation_id().0,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should exist");
    assert_eq!(budget.state, "uncertain");
    assert!(budget.actual_runs.is_none());
    let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
        .await
        .expect("receipt should query")
        .expect("receipt should exist");
    assert_eq!(receipt.state, "recovery_required");
    assert_eq!(
        receipt.safe_error_code.as_deref(),
        Some("provider_terminal_receipt_conflict")
    );
}
