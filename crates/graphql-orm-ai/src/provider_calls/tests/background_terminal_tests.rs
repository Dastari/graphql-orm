//! Atomic terminal commits of background responses.

use super::*;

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
    // The answer is recorded on the run row in the same transaction (#1606).
    assert_eq!(
        run.assistant_output_generation,
        Some(test.fixture.lease.lease_generation())
    );
    assert_eq!(run.assistant_output_generation, Some(run.lease_generation));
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
        // No answer was stored, so the run row records none (#1606).
        assert_eq!(run.assistant_output_generation, None);
        let budget = AiBudgetReservationRecord::find_by_id(
            &test.fixture.database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "committed");
        assert_eq!(budget.actual_runs, Some(1));
        let events = crate::persistence::AiSessionEventRecord::query(test.fixture.database.pool())
            .filter(crate::persistence::AiSessionEventRecordWhereInput {
                run_id: Some(graphql_orm::graphql::filters::UuidFilter {
                    eq: Some(test.fixture.lease.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all()
            .await
            .expect("session event query should succeed");
        let terminal_event = events
            .iter()
            .find(|event| matches!(event.event_type.as_str(), "run_failed" | "run_cancelled"))
            .expect("terminal run event should exist");
        let payload = crate::orm_runs::open_terminal_event_metadata(
            &terminal_event.event_type,
            &terminal_event.protected_payload,
        )
        .expect("terminal event metadata should validate")
        .expect("terminal event should carry metadata-only envelope");
        let failure = &payload["failure"];
        if status == ProviderBackgroundStatus::Cancelled {
            assert_eq!(
                failure["retryable"],
                serde_json::json!(true),
                "cancelled background run without tools or output must advertise retryable=true: {payload}"
            );
            assert_eq!(
                failure["admission"],
                serde_json::json!("allowed"),
                "cancelled background run without tools or output must advertise admission=allowed: {payload}"
            );
        } else {
            assert_eq!(
                failure["retryable"],
                serde_json::json!(false),
                "non-allowlisted {expected_error} must advertise retryable=false: {payload}"
            );
        }
    }
}

/// A response that was retrieved before the owner ended the session is not
/// written to it. The submission closes after its deadline instead.
#[cfg(feature = "provider-openai-core")]
#[tokio::test]
async fn background_terminal_commit_refuses_a_session_that_ended_after_the_retrieval() {
    for end in [SessionEnd::Archived, SessionEnd::Deleted] {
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
        let database = &test.fixture.database;
        test.clock.advance_seconds(10);
        let claim = test
            .service
            .claim_next("reconciler-ended-session")
            .await
            .expect("claim should not fail")
            .expect("submission should be eligible");
        let observation = OrmAiOpenAiBackgroundRetrievalService::new(
            database.clone(),
            test.fixture.runtime.clone(),
            test.fixture.audit.clone(),
            Arc::new(test.clock.clone()),
            AiOpenAiBackgroundRetrievalRoute::new("mock-profile", "local-mock", "retrieval-v1")
                .expect("retrieval route should validate"),
            AiOpenAiBackgroundRetrievalLimits::default(),
        )
        .retrieve(&claim)
        .await
        .expect("terminal response should retrieve");
        end.apply(
            database,
            &test.fixture.principal,
            test.fixture.lease.session_id(),
        )
        .await;

        let terminal = OrmAiOpenAiBackgroundTerminalService::new(
            database.clone(),
            test.fixture.runtime.clone(),
            Arc::new(TestUsageAccounting),
            Arc::new(test.clock.clone()),
            AiProviderOutputLimits::default(),
            Duration::minutes(5),
        )
        .expect("terminal service limits should validate")
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
        assert!(
            matches!(
                terminal.commit(&observation).await,
                Err(AiError::PersistenceFailed)
            ),
            "{end:?}"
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
        assert_eq!(record.state, "reconciling", "{end:?}");
        assert!(record.terminal_message_id.is_none(), "{end:?}");
        let budget = AiBudgetReservationRecord::find_by_id(
            database,
            &test.accepted.budget_reservation_id().0,
        )
        .await
        .expect("budget lookup should succeed")
        .expect("budget should exist");
        assert_eq!(budget.state, "uncertain", "{end:?}");

        test.clock.set(
            OffsetDateTime::from_unix_timestamp(
                record
                    .reconciliation_deadline
                    .expect("accepted submission should have a deadline"),
            )
            .expect("deadline should be valid"),
        );
        assert_eq!(
            test.service
                .close_expired()
                .await
                .expect("expiry should run"),
            1,
            "{end:?}"
        );
        assert_eq!(submission().await.state, "recovery_required", "{end:?}");
    }
}
