use super::background_reconciliation_tests::*;
use super::*;

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn failed_incomplete_and_cancelled_responses_commit_without_output() {
    for (status, receipt_kind, expected_submission_state, expected_error) in [
        (
            ProviderBackgroundStatus::Failed,
            "response_failed",
            "failed",
            "provider_response_failed",
        ),
        (
            ProviderBackgroundStatus::Incomplete,
            "response_incomplete",
            "failed",
            "provider_response_incomplete",
        ),
        (
            ProviderBackgroundStatus::Cancelled,
            "response_cancelled",
            "cancelled",
            "provider_response_cancelled",
        ),
    ] {
        let test = background_reconciliation_fixture_with_observation(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
            Arc::new(AllowAccess),
            ProviderBackgroundObservation::new(
                status,
                Vec::new(),
                Some(ProviderBackgroundUsage::new(7, 1, 2)),
            )
            .expect("terminal observation should validate"),
        )
        .await;
        insert_background_receipt(
            &test,
            test.accepted.provider_profile_id(),
            &format!("evt_{expected_error}"),
            receipt_kind,
            test.accepted.provider_response_id(),
        )
        .await;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next(&format!("reconciler-{expected_submission_state}"))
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
            .expect("terminal response should commit");
        match status {
            ProviderBackgroundStatus::Failed | ProviderBackgroundStatus::Incomplete => {
                assert_eq!(outcome, AiOpenAiBackgroundTerminalOutcome::Failed);
            }
            ProviderBackgroundStatus::Cancelled => {
                assert_eq!(outcome, AiOpenAiBackgroundTerminalOutcome::Cancelled);
            }
            _ => unreachable!("test cases are terminal failures or cancellation"),
        }
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist");
        assert_eq!(submission.state, expected_submission_state);
        assert_eq!(submission.safe_error_code.as_deref(), Some(expected_error));
        assert!(submission.terminal_message_id.is_none());
        let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.error_code.as_deref(), Some(expected_error));
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "committed");
        assert_eq!(budget.actual_runs, Some(1));
    }
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_retrieval_rejects_route_swap_without_provider_io() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-route-swap")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let route =
        AiOpenAiBackgroundRetrievalRoute::new("swapped-profile", "local-mock", "retrieval-v1")
            .expect("synthetic route should validate");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        test.fixture.audit.clone(),
        Arc::new(test.clock.clone()),
        route,
        AiOpenAiBackgroundRetrievalLimits::default(),
    );

    assert!(matches!(
        retrieval.retrieve(&claim).await,
        Err(AiError::EgressDenied)
    ));
    assert_eq!(test.fixture.mock.request_count(), 1);
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert!(submission.retrieval_egress_decision_id.is_none());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_retrieval_rechecks_access_after_egress_audit_before_provider_io() {
    let access_allowed = Arc::new(AtomicBool::new(true));
    let test = background_reconciliation_fixture_with_access(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
        Arc::new(RevocableAccess(access_allowed.clone())),
    )
    .await;
    test.clock.advance_seconds(10);
    let claim = test
        .service
        .claim_next("reconciler-revoked-access")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    let route = AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
        .expect("retrieval route should validate");
    let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
        test.fixture.database.clone(),
        test.fixture.runtime.clone(),
        Arc::new(RevokeAccessAfterAudit {
            audit: test.fixture.audit.clone(),
            access_allowed,
        }),
        Arc::new(test.clock.clone()),
        route,
        AiOpenAiBackgroundRetrievalLimits::default(),
    );

    assert!(matches!(
        retrieval.retrieve(&claim).await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(test.fixture.mock.request_count(), 1);
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert!(submission.retrieval_egress_decision_id.is_none());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn expired_reconciliation_claim_is_reclaimed_with_a_new_generation() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let stale = test
        .service
        .claim_next("reconciler-stale")
        .await
        .expect("first claim should not fail")
        .expect("submission should be eligible");
    test.clock.advance_seconds(61);
    let replacement = test
        .service
        .claim_next("reconciler-replacement")
        .await
        .expect("expired reclaim should not fail")
        .expect("expired claim should be reclaimable");
    assert_eq!(
        replacement.reconciliation_generation(),
        stale.reconciliation_generation() + 1
    );
    assert_eq!(replacement.worker_id(), "reconciler-replacement");
    assert_eq!(replacement.retry_count(), stale.retry_count());
    assert!(matches!(
        test.service.heartbeat(&stale).await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        test.service
            .release_before_retrieval(&stale, Duration::seconds(5))
            .await,
        Err(AiError::Conflict)
    ));
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn heartbeat_rotates_claim_and_only_current_claim_can_release() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let original = test
        .service
        .claim_next("reconciler-heartbeat")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    test.clock.advance_seconds(10);
    let renewed = test
        .service
        .heartbeat(&original)
        .await
        .expect("current claim should renew");
    assert_eq!(
        renewed.reconciliation_generation(),
        original.reconciliation_generation()
    );
    assert!(renewed.reconciliation_lease_expires_at() > original.reconciliation_lease_expires_at());
    assert!(matches!(
        test.service
            .release_before_retrieval(&original, Duration::seconds(5))
            .await,
        Err(AiError::Conflict)
    ));

    test.service
        .release_before_retrieval(&renewed, Duration::seconds(30))
        .await
        .expect("current pre-retrieval claim should release");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "waiting_provider");
    assert!(submission.reconciliation_owner.is_none());
    assert_eq!(
        submission.reconciliation_generation,
        renewed.reconciliation_generation()
    );
    assert!(submission.reconciliation_lease_expires_at.is_none());
    assert_eq!(
        submission.reconciliation_next_attempt_at,
        Some(test.clock.now().unix_timestamp() + 30)
    );
    assert_eq!(submission.reconciliation_retry_count, 1);
    let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::WaitingProvider.as_str());
    assert_eq!(run.attempt_id, Some(test.fixture.lease.attempt_id()));

    test.clock.advance_seconds(30);
    let replacement = test
        .service
        .claim_next("reconciler-after-release")
        .await
        .expect("scheduled claim should not fail")
        .expect("released submission should become eligible");
    assert_eq!(
        replacement.reconciliation_generation(),
        renewed.reconciliation_generation() + 1
    );
    assert_eq!(replacement.retry_count(), 1);
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn release_closes_retry_exhaustion_and_the_response_deadline() {
    let no_retry_limits = AiOpenAiBackgroundReconciliationLimits::new(
        Duration::seconds(10),
        Duration::minutes(1),
        16,
        0,
        4,
    )
    .expect("zero-retry worker limits should validate");
    let no_retry = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        no_retry_limits,
    )
    .await;
    let claim = no_retry
        .service
        .claim_next("reconciler-no-retry")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    no_retry
        .service
        .release_before_retrieval(&claim, Duration::seconds(1))
        .await
        .expect("retry exhaustion should close for recovery");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &no_retry.fixture.database,
        &no_retry.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "recovery_required");
    assert_eq!(
        submission.safe_error_code.as_deref(),
        Some("provider_response_retry_exhausted")
    );
    let run = AiRunRecord::find_by_id(
        &no_retry.fixture.database,
        &no_retry.fixture.lease.run_id().0,
    )
    .await
    .expect("run lookup should succeed")
    .expect("run should exist");
    assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());

    let deadline = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::new(Duration::seconds(30), Duration::seconds(30))
            .expect("short reconciliation windows should validate"),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let claim = deadline
        .service
        .claim_next("reconciler-deadline")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    assert_eq!(
        claim.reconciliation_lease_expires_at(),
        claim.reconciliation_deadline()
    );
    deadline
        .service
        .release_before_retrieval(&claim, Duration::seconds(30))
        .await
        .expect("deadline exhaustion should close for recovery");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &deadline.fixture.database,
        &deadline.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "recovery_required");
    assert_eq!(
        submission.safe_error_code.as_deref(),
        Some("provider_response_deadline_exhausted")
    );
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn expired_deadline_closure_is_atomic_and_idempotent() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::new(Duration::seconds(30), Duration::seconds(30))
            .expect("short reconciliation windows should validate"),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let receipt = insert_background_receipt(
        &test,
        test.accepted.provider_profile_id(),
        "evt_expired_deadline",
        "response_completed",
        test.accepted.provider_response_id(),
    )
    .await;
    test.service
        .claim_next("reconciler-expiring")
        .await
        .expect("claim should not fail")
        .expect("submission should be eligible");
    test.clock.advance_seconds(31);
    assert_eq!(
        test.service
            .close_expired()
            .await
            .expect("expired closure should succeed"),
        1
    );
    assert_eq!(
        test.service
            .close_expired()
            .await
            .expect("repeated closure should be idempotent"),
        0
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
        Some("provider_response_deadline_expired")
    );
    assert!(submission.reconciliation_owner.is_none());
    assert!(submission.reconciliation_lease_expires_at.is_none());
    assert!(submission.reconciliation_next_attempt_at.is_none());
    let run = AiRunRecord::find_by_id(&test.fixture.database, &test.fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        run.error_code.as_deref(),
        Some("provider_response_deadline_expired")
    );
    let budget = AiBudgetReservationRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.budget_reservation_id().0,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should remain durable");
    assert_eq!(budget.state, "uncertain");
    let receipt = AiProviderWebhookReceiptRecord::find_by_key(&test.fixture.database, &receipt)
        .await
        .expect("receipt should query")
        .expect("receipt should exist");
    assert_eq!(receipt.state, "recovery_required");
    assert_eq!(
        receipt.safe_error_code.as_deref(),
        Some("provider_response_deadline_expired")
    );
    let outcomes = test
        .fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRunAttemptOutcomeRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attempt outcomes should query");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].outcome_code,
        "provider_response_deadline_expired"
    );
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn migrated_row_without_a_deadline_remains_unclaimable() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let submission_id = test.accepted.submission_id();
    test.fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let submission = tx
                    .find_by_id::<AiProviderBackgroundSubmissionRecord>(&submission_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                        &submission.id,
                        submission.row_version,
                        AiProviderBackgroundSubmissionRecordWhereInput::default(),
                        UpdateAiProviderBackgroundSubmissionRecordInput {
                            reconciliation_deadline: Some(None),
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
        .expect("generated ORM should model a migrated legacy row");
    assert!(
        test.service
            .claim_next("reconciler-migrated-row")
            .await
            .expect("legacy-row scan should not fail")
            .is_none()
    );
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn extended_response_deadline_fails_closed_before_claiming() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    assert!(!test.accepted.provider_store());
    let submission_id = test.accepted.submission_id();
    test.fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let submission = tx
                    .find_by_id::<AiProviderBackgroundSubmissionRecord>(&submission_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let submitted_at = submission
                    .submitted_at
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                let outcome = tx
                    .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                        &submission.id,
                        submission.row_version,
                        AiProviderBackgroundSubmissionRecordWhereInput::default(),
                        UpdateAiProviderBackgroundSubmissionRecordInput {
                            reconciliation_deadline: Some(Some(submitted_at + 601)),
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
        .expect("generated ORM should mutate the adversarial deadline");
    assert!(matches!(
        test.service
            .claim_next("reconciler-extended-deadline")
            .await,
        Err(AiError::PersistenceFailed)
    ));
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn malformed_supporting_graph_fails_closed_before_claiming() {
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let run_id = test.fixture.lease.run_id();
    test.fixture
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
                            latest_checkpoint_id: Some(Some(Uuid::new_v4())),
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
        .expect("generated ORM should mutate the adversarial graph");
    assert!(matches!(
        test.service.claim_next("reconciler-malformed-graph").await,
        Err(AiError::PersistenceFailed)
    ));
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &test.fixture.database,
        &test.accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    assert_eq!(submission.state, "waiting_provider");
    assert_eq!(submission.reconciliation_generation, 0);
    assert!(submission.reconciliation_owner.is_none());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_submission_releases_budget_when_egress_audit_fails() {
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        });
    let fixture = fixture_with_provider(mock).await;
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        Arc::new(FailAudit),
        Arc::new(SystemClock),
    );

    assert!(matches!(
        service
            .submit(&fixture.lease, background_plan(&fixture))
            .await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
    let submissions = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderBackgroundSubmissionRecord>()
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("background submissions should query");
    assert!(submissions.is_empty());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_submission_releases_budget_when_prepare_fence_is_stale() {
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        });
    let fixture = fixture_with_provider(mock).await;
    fixture
        .run_service
        .heartbeat(&fixture.lease)
        .await
        .expect("test heartbeat should invalidate the original row version");
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    );

    assert!(matches!(
        service
            .submit(&fixture.lease, background_plan(&fixture))
            .await,
        Err(AiError::Conflict)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    assert_eq!(reservation_state(&fixture.database).await, "released");
    let submissions = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderBackgroundSubmissionRecord>()
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("background submissions should query");
    assert!(submissions.is_empty());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_submission_requires_an_explicit_output_ceiling() {
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        });
    let fixture = fixture_with_provider(mock).await;
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    );
    let mut plan = background_plan(&fixture);
    plan.request.maximum_output_tokens = None;

    assert!(matches!(
        service.submit(&fixture.lease, plan).await,
        Err(AiError::Conflict)
    ));
    assert_eq!(fixture.mock.request_count(), 0);
    let reservations = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiBudgetReservationRecord>()
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("budget reservations should query");
    assert!(reservations.is_empty());
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_submission_heartbeats_while_waiting_for_acknowledgement() {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission("resp_background_heartbeat_1", "queued", now)
        .with_background_delay(std::time::Duration::from_millis(1_200));
    let fixture = fixture_with_provider(mock).await;
    let before = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    let short_run_service = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(SystemClock),
        AiRunServiceLimits::new(Duration::seconds(3), Duration::hours(1), 16, 2, 8)
            .expect("short test lease should validate"),
    );
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        short_run_service,
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    );

    service
        .submit(&fixture.lease, background_plan(&fixture))
        .await
        .expect("slow acknowledgement should retain its exact fence");
    assert_eq!(fixture.mock.request_count(), 1);
    let after = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(after.state, AiRunState::WaitingProvider.as_str());
    assert!(after.row_version >= before.row_version + 3);
}

#[cfg(feature = "provider-openai-core")]
#[test]
fn background_reconciliation_windows_are_strictly_bounded() {
    assert_eq!(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationWindows::new(Duration::minutes(5), Duration::days(29),)
            .expect("default windows should validate")
    );
    assert!(
        AiOpenAiBackgroundReconciliationWindows::new(Duration::minutes(10), Duration::days(30),)
            .is_ok()
    );
    for invalid in [
        AiOpenAiBackgroundReconciliationWindows::new(Duration::ZERO, Duration::days(1)),
        AiOpenAiBackgroundReconciliationWindows::new(
            Duration::milliseconds(999),
            Duration::days(1),
        ),
        AiOpenAiBackgroundReconciliationWindows::new(Duration::minutes(1), Duration::ZERO),
        AiOpenAiBackgroundReconciliationWindows::new(
            Duration::minutes(10) + Duration::SECOND,
            Duration::days(1),
        ),
        AiOpenAiBackgroundReconciliationWindows::new(
            Duration::minutes(1),
            Duration::days(30) + Duration::SECOND,
        ),
    ] {
        assert!(matches!(invalid, Err(AiError::InvalidConfiguration(_))));
    }
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn future_provider_timestamp_cannot_extend_reconciliation_window() {
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission("resp_background_future_1", "queued", now + 3_600);
    let fixture = fixture_with_provider(mock).await;
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    )
    .with_reconciliation_windows(
        AiOpenAiBackgroundReconciliationWindows::new(Duration::seconds(30), Duration::seconds(30))
            .expect("test reconciliation windows should validate"),
    );

    let accepted = service
        .submit(&fixture.lease, background_plan(&fixture))
        .await
        .expect("future-skewed timestamp should not extend the local window");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &fixture.database,
        &accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("submission should exist");
    let submitted_at = submission
        .submitted_at
        .expect("accepted submission should record local time");
    assert_eq!(submission.reconciliation_deadline, Some(submitted_at + 30));
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn prior_background_schema_migrates_to_reconciliation_claim_fields() {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = AiSchemaModule;
    let mut prior_entities = module
        .entities()
        .iter()
        .copied()
        .filter(|entity| entity.table_name != "graphql_orm_ai_provider_background_submissions")
        .collect::<Vec<_>>();
    prior_entities.push(LegacyProviderBackgroundSubmissionRecord::metadata());
    let prior_plan = database
        .schema()
        .plan_migration_to_entities(
            "provider-background-prior-v1",
            "prior AI schema",
            &prior_entities,
        )
        .await
        .expect("prior AI schema should plan");
    database
        .schema()
        .apply_migration(&prior_plan, ApplyOptions::default())
        .await
        .expect("prior AI schema should apply");

    let current_plan = database
        .schema()
        .plan_migration_to_entities(
            "provider-background-current-v1",
            "current AI schema",
            module.entities(),
        )
        .await
        .expect("current AI schema should plan");
    database
        .schema()
        .apply_migration(&current_plan, ApplyOptions::default())
        .await
        .expect("background submission table should migrate without row rewrites");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn malformed_background_acknowledgement_closes_run_for_manual_recovery() {
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission(
            "invalid-response-id",
            "queued",
            OffsetDateTime::now_utc().unix_timestamp(),
        );
    let fixture = fixture_with_provider(mock).await;
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    );

    assert!(matches!(
        service
            .submit(&fixture.lease, background_plan(&fixture))
            .await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 1);
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        run.error_code.as_deref(),
        Some("provider_acknowledgement_not_persisted")
    );
    assert!(run.lease_owner.is_none());
    assert!(run.lease_expires_at.is_none());
    assert!(run.lease_heartbeat_at.is_none());

    let submissions = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderBackgroundSubmissionRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("submission should query");
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].state, "recovery_required");
    assert_eq!(
        submissions[0].safe_error_code.as_deref(),
        Some("provider_acknowledgement_not_persisted")
    );
    assert!(submissions[0].provider_response_id.is_none());
    assert!(submissions[0].provider_status.is_none());
    let reservation = AiBudgetReservationRecord::find_by_id(
        &fixture.database,
        &submissions[0].budget_reservation_id,
    )
    .await
    .expect("budget lookup should succeed")
    .expect("budget should exist");
    assert_eq!(reservation.state, "uncertain");

    let outcomes = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRunAttemptOutcomeRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attempt outcomes should query");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].attempt_id, fixture.lease.attempt_id());
    assert_eq!(
        outcomes[0].final_state,
        AiRunState::RecoveryRequired.as_str()
    );
    assert_eq!(
        outcomes[0].outcome_code,
        "provider_acknowledgement_not_persisted"
    );
}

#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn swapped_background_acknowledgement_binding_requires_manual_recovery() {
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission(
            "resp_background_swapped_1",
            "queued",
            OffsetDateTime::now_utc().unix_timestamp(),
        )
        .with_background_binding("swapped-model", 100, true);
    let fixture = fixture_with_provider(mock).await;
    let service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    );

    assert!(matches!(
        service
            .submit(&fixture.lease, background_plan(&fixture))
            .await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(fixture.mock.request_count(), 1);
    let submissions = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderBackgroundSubmissionRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("submission should query");
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].state, "recovery_required");
    assert!(submissions[0].provider_store.is_none());
    assert!(submissions[0].provider_response_id.is_none());
    assert_eq!(reservation_state(&fixture.database).await, "uncertain");
}
