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
    consume_approval_and_reclaim_lease, parked_wait_fixture, persist_approval_wait_graph,
};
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
