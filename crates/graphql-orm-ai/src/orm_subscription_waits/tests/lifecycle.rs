//! Registration, adoption, closure, restore and retention of durable waits.
use super::*;

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_registration_replay_and_atomic_adoption_are_bounded() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    assert_eq!(run.state, AiRunState::WaitingSubscription.as_str());
    assert!(run.attempt_id.is_none());
    assert!(run.lease_owner.is_none());
    assert!(run.lease_expires_at.is_none());

    fixture.source.push(fixture.event(1, "other"));
    assert!(matches!(
        fixture
            .service
            .process_next("subscription-worker-a")
            .await
            .expect("nonmatch processes"),
        AiSubscriptionWaitWorkerOutcome::Waiting { waiter_id }
            if waiter_id == registered.waiter_id()
    ));
    let after_nonmatch =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    assert_eq!(after_nonmatch.events_examined, 1);
    assert_eq!(after_nonmatch.state, "waiting");
    assert!(after_nonmatch.claim_owner.is_none());

    fixture.source.push(fixture.event(2, "wanted"));
    assert!(matches!(
        fixture
            .service
            .process_next("subscription-worker-b")
            .await
            .expect("matching event processes"),
        AiSubscriptionWaitWorkerOutcome::Queued { waiter_id, run_id }
            if waiter_id == registered.waiter_id() && run_id == registered.run_id()
    ));
    let adopted =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    assert_eq!(adopted.events_examined, 2);
    assert_eq!(adopted.state, "adopted");
    let queued = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    assert_eq!(queued.state, AiRunState::Queued.as_str());
    assert!(queued.latest_checkpoint_id.is_some());
    let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .expect("adoptions load");
    assert_eq!(adoptions.len(), 1);
    assert_eq!(adoptions[0].state, "queued");
    assert!(matches!(
        fixture
            .service
            .process_next("subscription-worker-c")
            .await
            .expect("adopted wait is not reclaimed"),
        AiSubscriptionWaitWorkerOutcome::Idle
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_retained_registration_parks_confirms_and_persist_loss_cleans_up() {
    let fixture = wait_fixture().await;
    let registered = fixture.register_retained().await;
    assert_eq!(fixture.provider_sessions.parks.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture
            .provider_sessions
            .confirmations
            .load(Ordering::SeqCst),
        1
    );
    assert_eq!(
        fixture
            .provider_sessions
            .cleanup_requests
            .load(Ordering::SeqCst),
        0
    );
    let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    assert_eq!(run.state, AiRunState::WaitingSubscription.as_str());
    assert!(run.lease_owner.is_none());

    let raced = wait_fixture().await;
    raced
        .provider_sessions
        .invalidate_registration_after_park
        .store(true, Ordering::SeqCst);
    assert!(raced.register_mode(true).await.is_err());
    assert_eq!(raced.provider_sessions.parks.load(Ordering::SeqCst), 1);
    assert_eq!(
        raced.provider_sessions.confirmations.load(Ordering::SeqCst),
        0
    );
    assert_eq!(
        raced
            .provider_sessions
            .cleanup_requests
            .load(Ordering::SeqCst),
        1
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_allowlisted_subscription_refuses_descriptor_fingerprint() {
    let mut fixture = wait_fixture().await;
    let unrestricted = fixture.register().await;
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unrestricted.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    assert_ne!(
        waiter.compiled_descriptor_fingerprint,
        fixture.capability_fingerprint
    );
    fixture.set_rules(|rules| {
        rules.allowed_tool_fingerprints =
            Some(BTreeSet::from([waiter.compiled_descriptor_fingerprint]));
    });

    assert!(matches!(
        fixture.register_mode(false).await,
        Err(AiError::Forbidden)
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_allowlisted_subscription_respects_other_rule_denials() {
    use crate::AiRuleApprovalRequirement::{
        DescriptorPolicy, NeverApplicationTools, OneShotForAllApplicationTools,
    };
    for (enabled, approval) in [
        (false, DescriptorPolicy),
        (true, OneShotForAllApplicationTools),
        (true, NeverApplicationTools),
    ] {
        let mut fixture = wait_fixture().await;
        let fingerprint = fixture.capability_fingerprint.clone();
        fixture.set_rules(|rules| {
            rules.allowed_tool_fingerprints = Some(BTreeSet::from([fingerprint]));
            rules.enabled = enabled;
            rules.approval_requirement = approval;
        });

        let result = fixture.register_mode(false).await;
        if enabled {
            assert!(matches!(result, Err(AiError::Forbidden)));
        } else {
            assert!(matches!(result, Err(AiError::Conflict)));
        }
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_allowlisted_subscription_registers_queues_at_event_limit_and_adopts_once() {
    let mut fixture = wait_fixture().await;
    let fingerprint = fixture.capability_fingerprint.clone();
    fixture.set_rules(|rules| {
        rules.allowed_tool_fingerprints = Some(BTreeSet::from([fingerprint]));
    });
    let registered = fixture
        .register_mode(false)
        .await
        .expect("the capability allowlist admits the direct subscription wait");
    fixture.source.push(fixture.event(1, "other-1"));
    assert!(matches!(
        fixture.service.process_next("limit-worker-a").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Waiting { .. })
    ));
    fixture.source.push(fixture.event(2, "other-2"));
    assert!(matches!(
        fixture.service.process_next("limit-worker-b").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));

    let claimed = fixture
        .run_service
        .claim_next("subscription-resume-worker")
        .await
        .expect("fresh attempt claims")
        .expect("queued adopted run exists");
    let lease = fixture
        .run_service
        .start(&claimed)
        .await
        .expect("fresh attempt starts");
    let checkpoint_id = lease.latest_checkpoint_id().expect("adoption checkpoint");
    let adopted = fixture
        .service
        .adopt_wait(&lease, checkpoint_id)
        .await
        .expect("adoption validates")
        .expect("subscription adoption exists");
    let _ = adopted;
    assert!(matches!(
        fixture.service.adopt_wait(&lease, checkpoint_id).await,
        Err(AiError::Conflict)
    ));
    let consumed = fixture
        .service
        .consume_wait_adoption(&lease, checkpoint_id)
        .await
        .expect("adoption consumes once");
    assert!(consumed.latest_checkpoint_id().is_none());
    assert!(matches!(
        fixture
            .service
            .consume_wait_adoption(&consumed, checkpoint_id)
            .await,
        Err(AiError::Conflict | AiError::NotFound)
    ));
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    let adoption = AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &checkpoint_id)
        .await
        .expect("adoption loads")
        .expect("adoption exists");
    assert_eq!(waiter.state, "adopted");
    assert_eq!(adoption.state, "consumed");
    assert!(adoption.consumed_at.is_some());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_supervised_adapter_adopts_the_same_wait_once() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("supervised-wait-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
    let claimed = fixture
        .run_service
        .claim_next("supervised-resume-worker")
        .await
        .expect("supervised fresh attempt claims")
        .expect("queued wait adoption exists");
    let lease = fixture
        .run_service
        .start(&claimed)
        .await
        .expect("supervised fresh attempt starts");
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        fixture.service.clone(),
        Arc::new(EmptySupervisedCheckpointControl),
    );
    let adopted = crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
        .await
        .expect("classified adoption validates")
        .expect("subscription checkpoint classifies");
    let crate::AiAdoptedClassifiedMutationBatch::Subscription(adopted) = adopted else {
        panic!("wait checkpoint must not be reinterpreted as a mutation checkpoint");
    };
    assert_eq!(
        adopted.checkpoint_id(),
        lease.latest_checkpoint_id().expect("wait checkpoint")
    );
    let consumed =
        crate::AiAgentSupervisedCheckpointControl::consume_subscription(&control, &lease, &adopted)
            .await
            .expect("supervised wait consumes");
    assert!(consumed.latest_checkpoint_id().is_none());
    assert!(matches!(
        crate::AiAgentSupervisedCheckpointControl::consume_subscription(
            &control, &consumed, &adopted,
        )
        .await,
        Err(AiError::Conflict | AiError::NotFound)
    ));
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    assert_eq!(waiter.state, "adopted");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_wait_claims_are_single_worker_fenced() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let (left, right) = tokio::join!(
        fixture.service.claim_next("racing-worker-left"),
        fixture.service.claim_next("racing-worker-right")
    );
    let claims = [left.expect("left claim"), right.expect("right claim")];
    assert_eq!(claims.iter().filter(|claim| claim.is_some()).count(), 1);
    let claim = claims.into_iter().flatten().next().expect("one winner");
    assert_eq!(claim.waiter_id(), registered.waiter_id());
    fixture
        .service
        .release_claim(&claim)
        .await
        .expect("winning fence releases");
    assert!(
        fixture
            .service
            .claim_next("racing-worker-after-release")
            .await
            .expect("later claim")
            .is_some()
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_wait_close_refuses_a_closed_epoch() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let claim = fixture
        .service
        .claim_next("closed-epoch-worker")
        .await
        .expect("claim")
        .expect("registered wait should claim");
    // Revoked authority routes the claim to its close transaction.
    fixture.principal_active.store(false, Ordering::SeqCst);
    crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
    assert!(matches!(
        fixture.service.process_claim(claim).await,
        Err(AiError::RuntimeNotReady)
    ));
    let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    assert_eq!(run.state, AiRunState::WaitingSubscription.as_str());
    assert!(matches!(
        fixture.service.claim_next("closed-epoch-worker-2").await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_reset_and_revocation_close_without_event_disclosure() {
    let reset = wait_fixture().await;
    let reset_wait = reset.register().await;
    reset
        .source
        .push(AiReplayableSubscriptionSourceItem::ResetRequired);
    assert!(matches!(
        reset.service.process_next("reset-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired { waiter_id, .. })
            if waiter_id == reset_wait.waiter_id()
    ));
    let reset_run = AiRunRecord::find_by_id(&reset.database, &reset_wait.run_id().0)
        .await
        .expect("reset run loads")
        .expect("reset run exists");
    assert_eq!(reset_run.state, AiRunState::RecoveryRequired.as_str());

    let revoked = wait_fixture().await;
    let revoked_wait = revoked.register().await;
    revoked.principal_active.store(false, Ordering::SeqCst);
    assert!(matches!(
        revoked.service.process_next("revoked-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
            if waiter_id == revoked_wait.waiter_id()
    ));
    let revoked_run = AiRunRecord::find_by_id(&revoked.database, &revoked_wait.run_id().0)
        .await
        .expect("revoked run loads")
        .expect("revoked run exists");
    assert_eq!(revoked_run.state, AiRunState::Failed.as_str());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_restore_and_retention_treat_recovery_waits_as_closed_tombstones() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let waiting_restore = crate::OrmAiRestoreFactCollector::new(fixture.database.clone())
        .collect("subscription-restore-test")
        .await
        .expect("waiting restore facts collect");
    assert_eq!(
        waiting_restore
            .audit_statuses()
            .get(&crate::AiRestoreAuditKind::CoordinatorCheckpoints),
        Some(&crate::AiRestoreAuditStatus::Invalid { count: 1 })
    );

    fixture
        .source
        .push(AiReplayableSubscriptionSourceItem::ResetRequired);
    assert!(matches!(
        fixture.service.process_next("restore-reset-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::RecoveryRequired { .. })
    ));
    let recovered_restore = crate::OrmAiRestoreFactCollector::new(fixture.database.clone())
        .collect("subscription-restore-test")
        .await
        .expect("recovery restore facts collect");
    assert_ne!(
        recovered_restore
            .audit_statuses()
            .get(&crate::AiRestoreAuditKind::CoordinatorCheckpoints),
        Some(&crate::AiRestoreAuditStatus::Invalid { count: 1 })
    );
    assert!(
        AiProviderSessionBindingRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("provider bindings load")
            .is_empty(),
        "stateless recovery has an exact provider-session absence proof"
    );

    AiRetentionPolicyRecord::insert(
        &fixture.database,
        CreateAiRetentionPolicyRecordInput {
            scope_key: Some(ai_scope_key(&fixture.scope)),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            message_retention_seconds: Some(60),
            delta_retention_seconds: 60,
            raw_payload_retention_seconds: 60,
            audit_retention_seconds: 60,
            deleted_content_purge_seconds: 60,
            provider_file_delete_required: true,
            inbox_event_retention_seconds: Some(60),
            inbox_minimum_events: Some(1),
        },
    )
    .await
    .expect("retention policy inserts");
    let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    AiSessionRecord::update_by_id(
        &fixture.database,
        &run.session_id,
        UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(TEST_NOW - 120)),
            ..Default::default()
        },
    )
    .await
    .expect("session deletion state updates")
    .expect("session remains");
    let retention = crate::OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiSessionRetentionLimits::default(),
    );
    for _ in 0..16 {
        retention
            .prune_session_content(None)
            .await
            .expect("bounded retention pass succeeds");
        let session = AiSessionRecord::find_by_id(&fixture.database, &run.session_id)
            .await
            .expect("session loads")
            .expect("redacted session shell remains");
        if session.state == "deleted" {
            break;
        }
    }
    let session = AiSessionRecord::find_by_id(&fixture.database, &run.session_id)
        .await
        .expect("session loads")
        .expect("redacted session shell remains");
    assert_eq!(session.state, "deleted");
    assert!(
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0,)
            .await
            .expect("waiter lookup succeeds")
            .is_none()
    );
    let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
        .await
        .expect("call loads")
        .expect("redacted call metadata remains");
    assert!(call.protected_arguments.is_none());
    assert!(call.protected_result.is_none());
    assert!(call.payload_purged_at.is_some());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_stop_closes_waiter_tool_and_run_once() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    let hub = Arc::new(crate::AiRunCancellationHub::new(8).expect("cancellation hub"));
    let cancellation = crate::OrmAiRunCancellationService::new(
        fixture.database.clone(),
        Arc::new(TestAccess(fixture.access_allowed.clone())),
        Arc::new(TestProtection),
        Arc::new(crate::DatabaseManagedContentProtector),
        Arc::new(TestPrincipalResolver {
            principal: fixture.principal.clone(),
            active: fixture.principal_active.clone(),
            clock: fixture.clock.clone(),
        }),
        fixture.clock.clone(),
        crate::AiRunCancellationLimits::default(),
        hub,
    );
    crate::AiRunCancellationService::request_cancellation(
        &cancellation,
        &fixture.principal,
        crate::CancelAiRunInput {
            session_id: run.session_id,
            run_id: run.id,
            client_request_id: Uuid::new_v4(),
        },
    )
    .await
    .expect("owner stops wait");
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
        .await
        .expect("call loads")
        .expect("call exists");
    let cancelled = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    assert_eq!(waiter.state, "cancelled");
    assert_eq!(call.state, "cancelled");
    assert_eq!(cancelled.state, AiRunState::Cancelled.as_str());
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("stopped-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Idle)
    ));
}

/// Deletes `session_id` and runs retention until it is finalized, or gives up
/// after a bounded number of passes.
#[cfg(feature = "sqlite")]
async fn delete_and_purge(
    fixture: &WaitFixture,
    session_id: Uuid,
    after_delete: impl AsyncFnOnce(&WaitFixture),
) -> bool {
    AiRetentionPolicyRecord::insert(
        &fixture.database,
        CreateAiRetentionPolicyRecordInput {
            scope_key: Some(ai_scope_key(&fixture.scope)),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            message_retention_seconds: Some(60),
            delta_retention_seconds: 60,
            raw_payload_retention_seconds: 60,
            audit_retention_seconds: 60,
            deleted_content_purge_seconds: 60,
            provider_file_delete_required: true,
            inbox_event_retention_seconds: Some(60),
            inbox_minimum_events: Some(1),
        },
    )
    .await
    .expect("retention policy inserts");
    AiSessionRecord::update_by_id(
        &fixture.database,
        &session_id,
        UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(TEST_NOW - 120)),
            ..Default::default()
        },
    )
    .await
    .expect("session deletion state updates")
    .expect("session remains");
    after_delete(fixture).await;
    let retention = crate::OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiSessionRetentionLimits::default(),
    );
    for _ in 0..16 {
        let report = retention
            .prune_session_content(None)
            .await
            .expect("bounded retention pass succeeds");
        assert_eq!(report.sessions_failed, 0, "{report:?}");
        let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .expect("session loads")
            .expect("redacted session shell remains");
        if session.state == "deleted" {
            return true;
        }
    }
    false
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_a_deleted_session_is_purged_while_its_run_waits_on_a_subscription() {
    for principal_active in [true, false] {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let session_id = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .unwrap()
            .unwrap()
            .session_id;
        fixture
            .principal_active
            .store(principal_active, Ordering::SeqCst);
        let purged = delete_and_purge(&fixture, session_id, async |fixture| {
            assert!(matches!(
                fixture.service.process_next("deleted-session-worker").await,
                Ok(AiSubscriptionWaitWorkerOutcome::Idle)
            ));
        })
        .await;
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .unwrap()
            .unwrap();
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        assert!(
            purged,
            "principal_active={principal_active}: run {} call {}",
            run.state, call.state
        );
    }
}
