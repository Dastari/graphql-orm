//! Background reconciliation claims, deadlines and windows.

use super::*;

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

#[cfg(all(feature = "provider-openai-core", feature = "sqlite"))]
#[tokio::test]
async fn background_reconciliation_claims_and_expires_after_2038() {
    use graphql_orm::graphql::orm::WriteBackend as _;

    // 2040-12-25, past the last signed 32-bit second.
    const AFTER_2038: i64 = 2_240_000_000;
    let test = background_reconciliation_fixture(
        AiOpenAiBackgroundReconciliationWindows::default(),
        AiOpenAiBackgroundReconciliationLimits::default(),
    )
    .await;
    let shift = AFTER_2038 - test.clock.now().unix_timestamp();
    crate::AiOrmBackend::execute_with_binds(
        test.fixture.database.pool(),
        "UPDATE graphql_orm_ai_provider_background_submissions SET \
         created_at = created_at + ?1, submitted_at = submitted_at + ?1, \
         provider_created_at = provider_created_at + ?1, \
         reconciliation_next_attempt_at = reconciliation_next_attempt_at + ?1, \
         reconciliation_deadline = reconciliation_deadline + ?1",
        &[graphql_orm::graphql::orm::SqlValue::Int(shift)],
    )
    .await
    .expect("submission times should shift");
    test.clock.advance_seconds(shift);
    let claim = test
        .service
        .claim_next("reconciler-after-2038")
        .await
        .expect("the scan should succeed after 2038")
        .expect("the submission should be eligible");
    assert!(claim.reconciliation_deadline().unix_timestamp() > AFTER_2038);
    assert!(
        test.service
            .claim_next("second-reconciler")
            .await
            .expect("the scan should succeed after 2038")
            .is_none(),
        "a live reconciliation lease is not taken over"
    );
    test.clock
        .advance_seconds(claim.reconciliation_deadline().unix_timestamp() - AFTER_2038 + 1);
    assert_eq!(
        test.service
            .close_expired()
            .await
            .expect("expiry should succeed after 2038"),
        1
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

/// The way out of a defect that nobody can repair.
#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn the_owner_can_cancel_a_run_whose_submission_is_defective() {
    for defect in [
        "UPDATE graphql_orm_ai_provider_background_submissions SET provider_model = 'changed'",
        // As a restore with an earlier release left it.
        "UPDATE graphql_orm_ai_runs SET state = 'recovery_required', attempt_id = NULL, \
         lease_generation = lease_generation + 1, error_code = 'restore_recovery_required'",
    ] {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let database = &test.fixture.database;
        crate::seeded_rows::execute(database, defect).await;
        assert!(matches!(
            test.service.claim_next("reconciler").await,
            Err(AiError::PersistenceFailed)
        ));
        let submission_id = test.accepted.submission_id();
        let postponed = AiProviderBackgroundSubmissionRecord::find_by_id(database, &submission_id)
            .await
            .expect("submission lookup should succeed")
            .expect("submission should exist");
        assert!(postponed.reconciliation_examine_after > 0);

        crate::OrmAiRunCancellationService::new(
            database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
            Arc::new(Resolver(test.fixture.principal.clone())),
            Arc::new(SystemClock),
            crate::AiRunCancellationLimits::default(),
            Arc::new(crate::AiRunCancellationHub::default()),
        )
        .request_cancellation(
            &test.fixture.principal,
            crate::CancelAiRunInput {
                session_id: test.fixture.lease.session_id().0,
                run_id: test.fixture.lease.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("the owner should be able to cancel the run");
        let cancelled = AiProviderBackgroundSubmissionRecord::find_by_id(database, &submission_id)
            .await
            .expect("submission lookup should succeed")
            .expect("submission should exist");
        assert_eq!(cancelled.state, "cancelled");
        // Nothing is left in the queue's index ranges.
        assert_eq!(cancelled.reconciliation_next_attempt_at, None);
        assert_eq!(cancelled.reconciliation_examine_after, 0);
    }
}

/// The whole path of a session that its owner deletes or archives while the
/// provider still works on a run.
#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn a_session_ended_during_a_background_run_closes_and_a_deleted_one_is_purged() {
    for delete in [true, false] {
        let test = background_reconciliation_fixture(
            AiOpenAiBackgroundReconciliationWindows::default(),
            AiOpenAiBackgroundReconciliationLimits::default(),
        )
        .await;
        let database = &test.fixture.database;
        let session_id = test.fixture.lease.session_id();
        let run_id = test.fixture.lease.run_id().0;
        let message_id = seed_message_of_run(&test).await;
        let sessions = OrmAiSessionService::new(
            database.clone(),
            Arc::new(AllowAccess),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
        );
        if delete {
            assert!(
                sessions
                    .delete_session(&test.fixture.principal, session_id)
                    .await
                    .expect("the owner should delete the session")
            );
        } else {
            sessions
                .archive_session(&test.fixture.principal, session_id)
                .await
                .expect("the owner should archive the session");
        }
        assert!(test.service.claim_next("reconciler").await.is_err());

        let deadline = AiProviderBackgroundSubmissionRecord::find_by_id(
            database,
            &test.accepted.submission_id(),
        )
        .await
        .expect("submission lookup should succeed")
        .expect("submission should exist")
        .reconciliation_deadline
        .expect("accepted submission should have a deadline");
        // Long after the content purge is due.
        let purge = Arc::new(FixedClock::new(
            OffsetDateTime::from_unix_timestamp(deadline + 3_600)
                .expect("purge time should be valid"),
        ));
        let retention = crate::OrmAiSessionRetentionService::new(
            database.clone(),
            purge.clone(),
            crate::AiSessionRetentionLimits::default(),
        );
        let passes = || async {
            for _ in 0..6 {
                let report = retention
                    .prune_session_content(None)
                    .await
                    .expect("retention should run");
                assert_eq!(report.sessions_failed, 0, "{report:?}");
            }
            let session = AiSessionRecord::find_by_id(database, &session_id.0)
                .await
                .expect("session lookup should succeed")
                .expect("session should exist");
            let message = AiMessageRecord::find_by_id(database, &message_id)
                .await
                .expect("message lookup should succeed")
                .expect("message should exist");
            (session, message)
        };
        // The open run keeps its content.
        let (session, message) = passes().await;
        assert_eq!(session.state, if delete { "deleting" } else { "archived" });
        assert!(message.protected_preview.is_some());

        test.clock
            .set(OffsetDateTime::from_unix_timestamp(deadline).expect("deadline should be valid"));
        assert_eq!(
            test.service
                .close_expired()
                .await
                .expect("expiry should run"),
            1
        );
        let run = AiRunRecord::find_by_id(database, &run_id)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.state, AiRunState::RecoveryRequired.as_str());

        let (session, message) = passes().await;
        assert!(message.protected_preview.is_none());
        assert_eq!(message.block_count, 0);
        if delete {
            assert_eq!(session.state, "deleted");
            assert!(session.title.is_empty());
        } else {
            assert_eq!(session.state, "archived");
            assert_eq!(session.title, "Provider call test");
        }
    }
}

/// Adds a finished message to the fixture's run, with a retention policy that
/// purges it after a minute.
#[cfg(feature = "provider-openai-core")]
async fn seed_message_of_run(test: &BackgroundReconciliationFixture) -> Uuid {
    let database = &test.fixture.database;
    let scope = &test.fixture.scope;
    AiRetentionPolicyRecord::insert(
        database,
        CreateAiRetentionPolicyRecordInput {
            scope_key: Some(crate::ai_scope_key(scope)),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            tenant_id: scope.tenant_id.clone(),
            message_retention_seconds: Some(60),
            delta_retention_seconds: 60,
            raw_payload_retention_seconds: 60,
            audit_retention_seconds: 60,
            deleted_content_purge_seconds: 60,
            provider_file_delete_required: false,
            inbox_event_retention_seconds: Some(60),
            inbox_minimum_events: Some(1),
        },
    )
    .await
    .expect("retention policy should insert");
    crate::seeded_rows::execute(
        database,
        "UPDATE graphql_orm_ai_sessions SET message_head = 1",
    )
    .await;
    let message_id = Uuid::new_v4();
    AiMessageRecord::insert(
        database,
        CreateAiMessageRecordInput {
            id: message_id,
            session_id: test.fixture.lease.session_id().0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(test.fixture.principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("test-content-hash".to_owned()),
            run_id: Some(test.fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: Some(json!({"protected": "preview"})),
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(test.clock.now().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .expect("message should insert");
    AiMessageBlockRecord::insert(
        database,
        CreateAiMessageBlockRecordInput {
            id: Uuid::new_v4(),
            message_id,
            block_index: 0,
            block_kind: "text".to_owned(),
            protected_content: json!({"protected": "content"}),
            byte_count: 7,
            line_count: 1,
        },
    )
    .await
    .expect("message block should insert");
    message_id
}
