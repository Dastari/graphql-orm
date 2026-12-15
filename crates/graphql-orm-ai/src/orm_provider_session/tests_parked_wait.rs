//! Unit tests for parked wait lifecycle, repair, handoff quarantine, and drift guards.

use agql_auth::Clock;
use graphql_orm::graphql::orm::ConditionalUpdateOutcome;
use time::Duration;
use uuid::Uuid;

use super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::tests_support::{
    ParkFixture, consume_approval_and_reclaim_lease, parked_wait_fixture,
    persist_approval_wait_graph, service_on,
};
use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::{AiApprovalRecord, AiRunRecord, AiSessionRecord};
use crate::{
    AiError, AiProviderSessionDescriptor, AiProviderSessionService, AiProviderSessionState,
    AiProviderSessionWaitIdentity, AiRunId,
};

#[tokio::test]
async fn parked_wait_lifecycle_is_exact_one_shot_and_openable() {
    let fixture = parked_wait_fixture().await;
    for mutate in 0..9 {
        let mut stale = fixture.request.clone();
        match mutate {
            0 => stale.claim.run_id = AiRunId::new(),
            1 => stale.claim.attempt_id = Uuid::new_v4(),
            2 => stale.claim.run_lease_generation += 1,
            3 => stale.source_checkpoint_id = Uuid::new_v4(),
            4 => stale.source_checkpoint_fingerprint = "0".repeat(64),
            5 => stale.continuation_fingerprint = "0".repeat(64),
            6 => stale.wait = AiProviderSessionWaitIdentity::approval(crate::AiApprovalId::new()),
            7 => stale.claim.transcript_fingerprint = "0".repeat(64),
            _ => {
                let descriptor = &stale.claim.descriptor;
                stale.claim.descriptor = AiProviderSessionDescriptor::new(
                    descriptor.provider_kind().clone(),
                    descriptor.provider_profile_id(),
                    descriptor.provider_model(),
                    descriptor.registration_fingerprint(),
                    descriptor.protocol_version(),
                    "0".repeat(64),
                )
                .expect("changed descriptor should remain structurally valid");
            }
        }
        assert!(matches!(
            fixture.service.park_for_wait(&fixture.lease, stale).await,
            Err(AiError::Conflict)
        ));
    }
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    assert_eq!(parked.source_run_id(), fixture.lease.run_id());
    assert!(!format!("{parked:?}").contains("parked-response"));
    let mut swapped = parked.clone();
    swapped.continuation_fingerprint = "0".repeat(64);
    assert!(matches!(
        fixture.service.confirm_parked_wait(&swapped).await,
        Err(AiError::Conflict)
    ));
    let tool_call_id = persist_approval_wait_graph(&fixture, &parked).await;
    fixture
        .service
        .confirm_parked_wait(&parked)
        .await
        .expect("exact cleared wait graph should confirm");
    fixture
        .service
        .confirm_parked_wait(&parked)
        .await
        .expect("same exact confirmation should be idempotent");
    let fresh_lease = consume_approval_and_reclaim_lease(&fixture, tool_call_id).await;
    let (left, right) = tokio::join!(
        fixture.service.reclaim_after_wait(&fresh_lease),
        fixture.service.reclaim_after_wait(&fresh_lease),
    );
    let claim = match (left, right) {
        (Ok(claim), Err(AiError::Conflict)) | (Err(AiError::Conflict), Ok(claim)) => claim,
        outcome => panic!("exactly one reclaim should win: {outcome:?}"),
    };
    assert_eq!(claim.binding_id(), fixture.binding_id);
    assert_eq!(claim.attempt_id(), fresh_lease.attempt_id());
    let opened = fixture
        .service
        .open_for_run(&fresh_lease, &claim)
        .await
        .expect("fresh claim should open exact protected cursor");
    assert_eq!(
        opened.cursor().expose_to_provider_adapter(),
        "parked-thread"
    );
    assert!(matches!(
        fixture.service.reclaim_after_wait(&fresh_lease).await,
        Err(AiError::Conflict)
    ));
}

#[tokio::test]
async fn committed_approval_wait_repairs_confirmation_after_process_loss() {
    let fixture = parked_wait_fixture().await;
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    let tool_call_id = persist_approval_wait_graph(&fixture, &parked).await;
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &fixture.approval_id.0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    assert!(matches!(
        AiApprovalRecord::compare_and_swap(
            &fixture.database,
            &approval.id,
            approval.row_version,
            crate::persistence::AiApprovalRecordWhereInput::default(),
            crate::persistence::UpdateAiApprovalRecordInput {
                state: Some("approved".to_owned()),
                approver_subject: Some(Some("parked-wait-owner".to_owned())),
                decided_at: Some(Some(fixture.clock.now().unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .expect("approval decision should persist"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    let run_service = crate::OrmAiRunService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .expect("test run limits should validate"),
    );
    assert!(
        run_service
            .claim_next_approved("premature-approval-worker")
            .await
            .expect("unconfirmed wait scan should remain safe")
            .is_none(),
        "an approved wait must not claim before exact confirmation"
    );

    let cleanup = fixture
        .service
        .claim_cleanup("parked-wait-repair-worker")
        .await
        .expect("maintenance should reconcile the committed wait");
    assert!(
        cleanup.is_none(),
        "an exact committed wait must not be deleted"
    );
    let binding =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .expect("binding lookup should succeed")
            .expect("binding should exist");
    assert!(binding.parked_confirmed_at.is_some());
    assert_eq!(
        binding.parked_checkpoint_id,
        AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist")
            .latest_checkpoint_id
    );

    let fresh_lease = consume_approval_and_reclaim_lease(&fixture, tool_call_id).await;
    let claim = fixture
        .service
        .reclaim_after_wait(&fresh_lease)
        .await
        .expect("repaired exact wait should reclaim once");
    fixture
        .service
        .open_for_run(&fresh_lease, &claim)
        .await
        .expect("repaired retained cursor should open");
}

#[tokio::test]
async fn unconfirmed_expired_park_converges_to_cleanup_not_reclaim() {
    let fixture = parked_wait_fixture().await;
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    assert_eq!(parked.wait(), fixture.request.wait());
    fixture.clock.advance_seconds(6 * 60);
    let cleanup = fixture
        .service
        .claim_cleanup("parked-wait-cleanup-worker")
        .await
        .expect("expired unconfirmed park should scan")
        .expect("expired unconfirmed park should require deletion");
    assert_eq!(cleanup.binding_id(), fixture.binding_id);
    assert!(matches!(
        fixture.service.reclaim_after_wait(&fixture.lease).await,
        Err(AiError::Conflict | AiError::ReauthorizationFailed)
    ));
}

#[tokio::test]
async fn failed_wait_handoff_immediately_quarantines_the_exact_park() {
    let fixture = parked_wait_fixture().await;
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    let mut swapped = parked.clone();
    swapped.park_generation += 1;
    assert!(matches!(
        fixture
            .service
            .require_parked_wait_cleanup(&swapped, "provider_session_approval_staging_failed",)
            .await,
        Err(AiError::Conflict)
    ));
    fixture
        .service
        .require_parked_wait_cleanup(&parked, "provider_session_approval_staging_failed")
        .await
        .expect("exact failed handoff should require cleanup immediately");
    let cleanup = fixture
        .service
        .claim_cleanup("failed-wait-handoff-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("failed wait handoff should be immediately eligible");
    assert_eq!(cleanup.binding_id(), fixture.binding_id);
    assert!(matches!(
        fixture.service.confirm_parked_wait(&parked).await,
        Err(AiError::Conflict)
    ));
}

#[tokio::test]
async fn ambiguous_wait_handoff_quarantines_claimed_or_unconfirmed_parked_state() {
    let claimed = parked_wait_fixture().await;
    let mut swapped = claimed.request.clone();
    swapped.wait = AiProviderSessionWaitIdentity::approval(crate::AiApprovalId::new());
    assert!(matches!(
        claimed
            .service
            .require_wait_handoff_cleanup(&swapped, "provider_session_approval_park_ambiguous",)
            .await,
        Err(AiError::Conflict)
    ));
    claimed
        .service
        .require_wait_handoff_cleanup(
            &claimed.request,
            "provider_session_approval_request_invalid",
        )
        .await
        .expect("exact still-claimed handoff should require cleanup");
    let cleanup = claimed
        .service
        .claim_cleanup("claimed-handoff-cleaner")
        .await
        .expect("claimed handoff cleanup should scan")
        .expect("claimed cursor must not remain eligible");
    assert_eq!(cleanup.binding_id(), claimed.binding_id);

    let ambiguous = parked_wait_fixture().await;
    ambiguous
        .service
        .park_for_wait(&ambiguous.lease, ambiguous.request.clone())
        .await
        .expect("parking commit should win before response ambiguity");
    ambiguous
        .service
        .require_wait_handoff_cleanup(
            &ambiguous.request,
            "provider_session_approval_park_ambiguous",
        )
        .await
        .expect("exact unconfirmed parked handoff should require cleanup");
    let cleanup = ambiguous
        .service
        .claim_cleanup("ambiguous-park-cleaner")
        .await
        .expect("ambiguous park cleanup should scan")
        .expect("ambiguous parked cursor must not remain eligible");
    assert_eq!(cleanup.binding_id(), ambiguous.binding_id);
}

#[tokio::test]
async fn owner_scope_drift_and_restore_quarantine_cannot_park() {
    let owner_drift = parked_wait_fixture().await;
    let session =
        AiSessionRecord::find_by_id(&owner_drift.database, &owner_drift.lease.session_id().0)
            .await
            .expect("session lookup should succeed")
            .expect("session should exist");
    assert!(matches!(
        AiSessionRecord::compare_and_swap(
            &owner_drift.database,
            &session.id,
            session.row_version,
            crate::persistence::AiSessionRecordWhereInput::default(),
            crate::persistence::UpdateAiSessionRecordInput {
                owner_subject: Some("changed-owner".to_owned()),
                scope_id: Some("changed-scope".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("owner/scope drift should persist"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    assert!(matches!(
        owner_drift
            .service
            .park_for_wait(&owner_drift.lease, owner_drift.request.clone())
            .await,
        Err(AiError::NotFound | AiError::Conflict)
    ));

    let quarantined = parked_wait_fixture().await;
    let binding =
        AiProviderSessionBindingRecord::find_by_id(&quarantined.database, &quarantined.binding_id)
            .await
            .expect("binding lookup should succeed")
            .expect("binding should exist");
    assert!(matches!(
        AiProviderSessionBindingRecord::compare_and_swap(
            &quarantined.database,
            &binding.id,
            binding.row_version,
            AiProviderSessionBindingRecordWhereInput::default(),
            UpdateAiProviderSessionBindingRecordInput {
                state: Some(
                    AiProviderSessionState::RestoreQuarantined
                        .as_str()
                        .to_owned(),
                ),
                claimed_run_id: Some(None),
                claimed_attempt_id: Some(None),
                claimed_run_lease_generation: Some(None),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                cleanup_reason_code: Some(Some("provider_session_restore_quarantined".to_owned(),)),
                ..Default::default()
            },
        )
        .await
        .expect("restore quarantine should persist"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    assert!(
        quarantined
            .service
            .park_for_wait(&quarantined.lease, quarantined.request)
            .await
            .is_err(),
        "restore-quarantined provider state must never park or resume",
    );
}

async fn binding(fixture: &ParkFixture) -> AiProviderSessionBindingRecord {
    AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
        .await
        .expect("binding lookup should succeed")
        .expect("binding should exist")
}

async fn approve(fixture: &ParkFixture) {
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &fixture.approval_id.0,
        crate::persistence::UpdateAiApprovalRecordInput {
            state: Some("approved".to_owned()),
            approver_subject: Some(Some("parked-wait-owner".to_owned())),
            decided_at: Some(Some(fixture.clock.now().unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .expect("approval decision should persist");
}

/// Provider cleanup deletes the remote conversation, so a wait it cannot read
/// must not look like a closed one.
#[tokio::test]
async fn cleanup_keeps_a_parked_session_whose_wait_is_hidden() {
    for confirmed in [true, false] {
        for entity in ["AiRunRecord", "AiApprovalRecord", "AiRunCheckpointRecord"] {
            let context = format!("confirmed={confirmed} {entity}");
            let fixture = parked_wait_fixture().await;
            let parked = fixture
                .service
                .park_for_wait(&fixture.lease, fixture.request.clone())
                .await
                .expect("exact provider session should park");
            persist_approval_wait_graph(&fixture, &parked).await;
            if confirmed {
                fixture
                    .service
                    .confirm_parked_wait(&parked)
                    .await
                    .expect("exact wait should confirm");
            }
            // The claim that parked the session has lapsed; the wait has not.
            fixture.clock.advance_seconds(6 * 60);
            let rows = HiddenRows::default();
            rows.hide(
                entity,
                match entity {
                    "AiRunRecord" => fixture.lease.run_id().0,
                    "AiApprovalRecord" => fixture.approval_id.0,
                    _ => fixture.source_checkpoint.id,
                },
            );
            let before = binding(&fixture).await;
            let service = service_on(&fixture, rows.guard(&fixture.database));
            for _ in 0..2 {
                let claim = service
                    .claim_cleanup("filtered-cleaner")
                    .await
                    .expect("a hidden row must not fail the scan");
                assert!(claim.is_none(), "{context}");
            }
            let after = binding(&fixture).await;
            assert_eq!(after.state, before.state, "{context}");
            assert_eq!(after.row_version, before.row_version, "{context}");

            rows.show_all();
            assert!(
                service
                    .claim_cleanup("unfiltered-cleaner")
                    .await
                    .expect("cleanup scan should succeed")
                    .is_none(),
                "{context}"
            );
            assert!(
                binding(&fixture).await.parked_confirmed_at.is_some(),
                "{context}: the live wait should be confirmed"
            );
        }
    }
}

/// A hidden row delays cleanup; it cannot postpone it past the wait's own end.
#[tokio::test]
async fn cleanup_of_a_hidden_wait_still_follows_its_expiry() {
    let fixture = parked_wait_fixture().await;
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    persist_approval_wait_graph(&fixture, &parked).await;
    fixture
        .service
        .confirm_parked_wait(&parked)
        .await
        .expect("exact wait should confirm");
    fixture.clock.advance_seconds(11 * 60);
    let rows = HiddenRows::default();
    rows.hide("AiRunRecord", fixture.lease.run_id().0);
    let claim = service_on(&fixture, rows.guard(&fixture.database))
        .claim_cleanup("expired-wait-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("an expired wait should be cleaned up");
    assert_eq!(claim.binding_id(), fixture.binding_id);
}

#[tokio::test]
async fn cleanup_claims_a_parked_session_whose_run_is_gone() {
    let fixture = parked_wait_fixture().await;
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    persist_approval_wait_graph(&fixture, &parked).await;
    fixture
        .service
        .confirm_parked_wait(&parked)
        .await
        .expect("exact wait should confirm");
    AiRunRecord::delete_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run should delete");
    let claim = fixture
        .service
        .claim_cleanup("missing-run-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("a session without its run should be cleaned up");
    assert_eq!(claim.binding_id(), fixture.binding_id);
}

#[tokio::test]
async fn an_approved_parked_wait_outlives_a_hidden_linked_row() {
    for entity in [
        "AiRunRecord",
        "AiToolCallRecord",
        "AiRunStepRecord",
        "AiRunCheckpointRecord",
        "AiBudgetReservationRecord",
        "AiRunAttemptOutcomeRecord",
        "AiProviderSessionBindingRecord",
    ] {
        let fixture = parked_wait_fixture().await;
        let parked = fixture
            .service
            .park_for_wait(&fixture.lease, fixture.request.clone())
            .await
            .expect("exact provider session should park");
        let tool_call_id = persist_approval_wait_graph(&fixture, &parked).await;
        fixture
            .service
            .confirm_parked_wait(&parked)
            .await
            .expect("exact wait should confirm");
        approve(&fixture).await;
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        let rows = HiddenRows::default();
        rows.hide(
            entity,
            match entity {
                "AiRunRecord" => run.id,
                "AiToolCallRecord" | "AiRunStepRecord" => tool_call_id,
                "AiRunCheckpointRecord" => run.latest_checkpoint_id.unwrap(),
                "AiBudgetReservationRecord" => {
                    fixture.source_checkpoint.budget_reservation_id.unwrap()
                }
                "AiProviderSessionBindingRecord" => fixture.binding_id,
                _ => fixture.lease.attempt_id(),
            },
        );
        let runs = crate::OrmAiRunService::new(
            rows.guard(&fixture.database),
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                .expect("test run limits should validate"),
        );
        assert!(
            matches!(
                runs.claim_next_approved("filtered-approval-worker").await,
                Err(AiError::PersistenceFailed)
            ),
            "{entity}"
        );
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &fixture.approval_id.0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        assert_eq!(approval.state, "approved", "{entity}");
        assert_eq!(approval.consumed_uses, 0, "{entity}");
        let after = AiRunRecord::find_by_id(&fixture.database, &run.id)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(after.state, "waiting_approval", "{entity}");
        assert_eq!(after.row_version, run.row_version, "{entity}");

        rows.show_all();
        let claim = runs
            .claim_next_approved("approval-worker")
            .await
            .expect("claim should succeed")
            .expect("the approved wait should be claimed");
        assert_eq!(claim.approval_id(), fixture.approval_id, "{entity}");
    }
}

/// A step that can be read and does not match is a defect, unlike one that is
/// not found.
#[tokio::test]
async fn an_approved_parked_wait_with_a_mismatched_step_expires() {
    for mismatch in ["run", "state", "generation", "finished"] {
        let fixture = parked_wait_fixture().await;
        let parked = fixture
            .service
            .park_for_wait(&fixture.lease, fixture.request.clone())
            .await
            .expect("exact provider session should park");
        let tool_call_id = persist_approval_wait_graph(&fixture, &parked).await;
        fixture
            .service
            .confirm_parked_wait(&parked)
            .await
            .expect("exact wait should confirm");
        approve(&fixture).await;
        let mut update = crate::persistence::UpdateAiRunStepRecordInput::default();
        match mismatch {
            "run" => update.run_id = Some(Uuid::new_v4()),
            "state" => update.state = Some("completed".to_owned()),
            "generation" => update.lease_generation = Some(fixture.lease.lease_generation() + 1),
            _ => update.finished_at = Some(Some(fixture.clock.now().unix_timestamp())),
        }
        crate::persistence::AiRunStepRecord::update_by_id(&fixture.database, &tool_call_id, update)
            .await
            .expect("step should update")
            .expect("step should exist");
        let runs = crate::OrmAiRunService::new(
            fixture.database.clone(),
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                .expect("test run limits should validate"),
        );
        let claim = runs
            .claim_next_approved("mismatched-step-worker")
            .await
            .expect("a defective approval should not fail the scan");
        assert!(claim.is_none(), "{mismatch}");
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &fixture.approval_id.0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        assert_eq!(approval.state, "expired", "{mismatch}");
        assert_eq!(approval.consumed_uses, 0, "{mismatch}");
    }
}

/// A run that never reached its wait has nothing to confirm, so its park is
/// cleaned up when its claim lapses, whichever other rows can be read.
#[tokio::test]
async fn a_lapsed_park_of_a_run_that_is_not_waiting_is_cleaned_up() {
    let fixture = parked_wait_fixture().await;
    fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    assert_ne!(run.state, "waiting_approval");
    let rows = HiddenRows::default();
    rows.hide("AiRunCheckpointRecord", fixture.source_checkpoint.id);
    let service = service_on(&fixture, rows.guard(&fixture.database));
    assert!(
        service
            .claim_cleanup("filtered-cleaner")
            .await
            .expect("cleanup scan should succeed")
            .is_none(),
        "the claim that parked the session has not lapsed"
    );
    fixture.clock.advance_seconds(6 * 60);
    let claim = service
        .claim_cleanup("filtered-cleaner")
        .await
        .expect("cleanup scan should succeed")
        .expect("a park without a wait should be cleaned up");
    assert_eq!(claim.binding_id(), fixture.binding_id);
}

/// Claiming a parked approved run starts a new lease generation, but runs
/// nothing. What was known about earlier calls therefore still holds: a run that
/// fails before the approval is used can be retried, unless it could not be
/// retried before the claim either.
#[tokio::test]
async fn claiming_a_parked_approval_keeps_what_is_known_about_earlier_calls() {
    for (known, expected_after, admission) in [
        (Some(1), Some(2), "allowed"),
        (Some(0), Some(0), "refused_uncertain"),
        // Decided by its calls: the only change was never approved for use.
        (None, None, "allowed"),
    ] {
        let fixture = parked_wait_fixture().await;
        let parked = fixture
            .service
            .park_for_wait(&fixture.lease, fixture.request.clone())
            .await
            .expect("exact provider session should park");
        persist_approval_wait_graph(&fixture, &parked).await;
        fixture
            .service
            .confirm_parked_wait(&parked)
            .await
            .expect("exact wait should confirm");
        approve(&fixture).await;
        let run_id = fixture.lease.run_id().0;
        AiRunRecord::update_by_id(
            &fixture.database,
            &run_id,
            crate::persistence::UpdateAiRunRecordInput {
                effect_free_generation: Some(known),
                ..Default::default()
            },
        )
        .await
        .expect("evidence should persist");
        let runs = crate::OrmAiRunService::new(
            fixture.database.clone(),
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
                .expect("test run limits should validate"),
        );
        let claim = runs
            .claim_next_approved("approval-worker")
            .await
            .expect("claim should succeed")
            .expect("the approved wait should be claimed");
        assert_eq!(claim.lease().lease_generation(), 2);
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
        assert_eq!(run.effect_free_generation, expected_after, "{known:?}");

        runs.finish(
            claim.lease(),
            crate::AiRunCompletion::new(
                crate::AiRunState::Failed,
                "runtime_not_ready",
                Some("runtime_not_ready".to_owned()),
                None,
            )
            .expect("completion should validate"),
        )
        .await
        .expect("the claimed run should close");
        let events = crate::persistence::AiSessionEventRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("event lookup should succeed");
        let event = events
            .iter()
            .find(|event| event.event_type == "run_failed")
            .expect("the run should have failed");
        let metadata = crate::orm_runs::open_terminal_event_metadata(
            &event.event_type,
            &event.protected_payload,
        )
        .expect("the terminal event should open")
        .expect("the terminal event should carry metadata");
        assert_eq!(metadata["failure"]["admission"], admission, "{known:?}");
    }
}
