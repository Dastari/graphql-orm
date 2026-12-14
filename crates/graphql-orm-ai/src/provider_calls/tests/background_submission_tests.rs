//! Background submission: budget, egress and acknowledgement binding.

use super::*;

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
    let release_background = Arc::new(tokio::sync::Notify::new());
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission("resp_background_heartbeat_1", "queued", now)
        .with_background_gate(release_background.clone());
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

    let database = fixture.database.clone();
    let run_id = fixture.lease.run_id().0;
    let target_version = before.row_version + 2;
    // Hold the provider acknowledgement open until at least one durable
    // heartbeat advances the run's row version past the pre-submit fence.
    let wait_for_heartbeat = async move {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let current = AiRunRecord::find_by_id(&database, &run_id)
                    .await
                    .expect("run lookup should succeed")
                    .expect("run should exist");
                if current.row_version >= target_version {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("background submission must renew its lease while waiting");
        release_background.notify_one();
    };
    let (submitted, ()) = tokio::join!(
        service.submit(&fixture.lease, background_plan(&fixture)),
        wait_for_heartbeat,
    );
    submitted.expect("slow acknowledgement should retain its exact fence");
    assert_eq!(fixture.mock.request_count(), 1);
    let after = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_eq!(after.state, AiRunState::WaitingProvider.as_str());
    assert!(after.row_version >= before.row_version + 3);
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
