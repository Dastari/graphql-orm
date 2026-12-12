//! Background retrieval egress, backoff and failure classification.

use super::*;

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

/// The owner can end the session after a worker claimed its submission: before
/// the retrieval starts, or while it authorizes the request. Neither may reach
/// the provider, the next claim waits, and the run closes after its deadline.
#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_retrieval_refuses_a_session_that_ended_after_the_claim() {
    for end in [SessionEnd::Archived, SessionEnd::Deleted] {
        for during_authorization in [false, true] {
            let context = format!("{end:?}, during authorization: {during_authorization}");
            let test = background_reconciliation_fixture(
                AiOpenAiBackgroundReconciliationWindows::default(),
                AiOpenAiBackgroundReconciliationLimits::default(),
            )
            .await;
            let database = &test.fixture.database;
            test.clock.advance_seconds(10);
            let claim = test
                .service
                .claim_next("reconciler-ended-session")
                .await
                .expect("claim should not fail")
                .expect("submission should be eligible");
            let session_id = test.fixture.lease.session_id();
            let audit: Arc<dyn AiEgressDecisionAudit> = if during_authorization {
                Arc::new(EndSessionAfterAudit {
                    audit: test.fixture.audit.clone(),
                    end,
                    database: database.clone(),
                    principal: test.fixture.principal.clone(),
                    session_id,
                })
            } else {
                end.apply(database, &test.fixture.principal, session_id)
                    .await;
                test.fixture.audit.clone()
            };
            let retrieval = OrmAiOpenAiBackgroundRetrievalService::new(
                database.clone(),
                test.fixture.runtime.clone(),
                audit,
                Arc::new(test.clock.clone()),
                AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                    .expect("retrieval route should validate"),
                AiOpenAiBackgroundRetrievalLimits::default(),
            );
            let decisions = egress_decisions(database).await;
            assert!(
                matches!(
                    retrieval.retrieve(&claim).await,
                    Err(AiError::PersistenceFailed)
                ),
                "{context}"
            );
            // Only the original submission reached the provider.
            assert_eq!(test.fixture.mock.request_count(), 1, "{context}");
            assert_eq!(
                egress_decisions(database).await - decisions,
                usize::from(during_authorization),
                "{context}"
            );
            let submission = || async {
                AiProviderBackgroundSubmissionRecord::find_by_id(
                    database,
                    &test.accepted.submission_id(),
                )
                .await
                .expect("submission lookup should succeed")
                .expect("submission should exist")
            };
            let record = submission().await;
            assert!(record.retrieval_egress_decision_id.is_none(), "{context}");
            let deadline = record
                .reconciliation_deadline
                .expect("accepted submission should have a deadline");

            test.clock.advance_seconds(61);
            assert!(
                test.service
                    .claim_next("reconciler-next")
                    .await
                    .expect("an ended session is no error")
                    .is_none(),
                "{context}"
            );
            test.clock.set(
                OffsetDateTime::from_unix_timestamp(deadline).expect("deadline should be valid"),
            );
            assert_eq!(
                test.service
                    .close_expired()
                    .await
                    .expect("expiry should run"),
                1,
                "{context}"
            );
            assert_eq!(submission().await.state, "recovery_required", "{context}");
        }
    }
}

/// How many egress decisions the store holds.
#[cfg(feature = "provider-openai-core")]
async fn egress_decisions(database: &Database<SqliteBackend>) -> usize {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiEgressEventRecord>()
                    .limit(16)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("egress audit should query")
        .len()
}
