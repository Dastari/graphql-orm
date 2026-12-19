use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use crate::persistence::{AiApprovalRecord, AiAuditEventRecord, UpdateAiApprovalRecordInput};
use crate::{
    AI_APPROVAL_LIFETIME_CEILING, AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME, AiApprovalDecision,
    AiApprovalService as _, AiApprovalServiceLimits, AiError, DecideAiApprovalInput,
};

use super::support::{Fixture, approval_binding, fixture, seed_running_tool};

async fn set_recent_mfa_required(fixture: &Fixture, id: Uuid, required: bool) {
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiApprovalRecord>(
                    &id,
                    UpdateAiApprovalRecordInput {
                        recent_mfa_required: Some(required),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("approval row should update");
}

#[tokio::test]
async fn high_impact_approval_forces_step_up_even_when_the_caller_waives_it() {
    let fixture = fixture().await;
    let (running, tool_call_id) = seed_running_tool(&fixture).await;
    let (binding, preview) = approval_binding(&fixture, &running, tool_call_id);
    // The fixture tool is HighImpact; the caller asks for no step-up.
    let requested = fixture
        .approval_service
        .request_approval(
            &running,
            binding,
            preview,
            fixture.now + Duration::hours(4),
            false,
        )
        .await
        .expect("approval request should park the run");
    let id = requested.approval_id().0;
    let stored = AiApprovalRecord::find_by_id(&fixture.database, &id)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should be durable");
    assert!(stored.recent_mfa_required);

    // An approval staged before step-up was forced has the flag clear.
    // HighImpact risk still gates its decision and its view.
    set_recent_mfa_required(&fixture, id, false).await;
    let view = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .expect("approval read should succeed")
        .expect("approval should remain visible");
    assert!(view.recent_mfa_required);
    // The principal's MFA is now older than the two-hour policy.
    fixture.clock.advance_seconds(3 * 3_600);
    for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
        assert!(matches!(
            fixture
                .approval_service
                .decide_approval(
                    &fixture.principal,
                    DecideAiApprovalInput {
                        id,
                        decision,
                        expected_version: view.row_version,
                    },
                )
                .await,
            Err(AiError::RecentMfaRequired)
        ));
    }
    let unchanged = AiApprovalRecord::find_by_id(&fixture.database, &id)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should be durable");
    assert_eq!(unchanged.state, "pending");
}

#[tokio::test]
async fn approval_lifetime_cap_has_a_ceiling_and_a_host_configurable_default() {
    assert_eq!(
        AiApprovalServiceLimits::default().maximum_approval_lifetime(),
        AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME
    );
    assert!(AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME <= AI_APPROVAL_LIFETIME_CEILING);
    assert!(
        AiApprovalServiceLimits::new(Duration::seconds(60), AI_APPROVAL_LIFETIME_CEILING).is_ok()
    );
    // Before the ceiling any positive lifetime was accepted.
    for lifetime in [
        AI_APPROVAL_LIFETIME_CEILING + Duration::seconds(1),
        Duration::days(3_650),
    ] {
        assert!(matches!(
            AiApprovalServiceLimits::new(Duration::seconds(60), lifetime),
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    // The configured cap bounds every requested expiry.
    let fixture = fixture().await;
    let capped = fixture.approval_service.clone().with_limits(
        AiApprovalServiceLimits::new(Duration::seconds(60), Duration::minutes(2))
            .expect("lower cap should validate"),
    );
    let (running, tool_call_id) = seed_running_tool(&fixture).await;
    let (binding, preview) = approval_binding(&fixture, &running, tool_call_id);
    assert!(matches!(
        capped
            .request_approval(
                &running,
                binding.clone(),
                preview.clone(),
                fixture.now + Duration::minutes(2) + Duration::seconds(1),
                true,
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    let requested = capped
        .request_approval(
            &running,
            binding,
            preview,
            fixture.now + Duration::minutes(2),
            true,
        )
        .await
        .expect("an expiry at the cap should be accepted");
    let stored = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should be durable");
    assert_eq!(
        stored.expires_at,
        (fixture.now + Duration::minutes(2)).unix_timestamp()
    );
}

#[tokio::test]
async fn approval_is_preview_bound_recent_mfa_gated_and_consumed_once() {
    let fixture = fixture().await;
    let (stale_running, stale_tool_call_id) = seed_running_tool(&fixture).await;
    let (stale_binding, stale_preview) =
        approval_binding(&fixture, &stale_running, stale_tool_call_id);
    let stale_requested = fixture
        .approval_service
        .request_approval(
            &stale_running,
            stale_binding,
            stale_preview,
            fixture.now + Duration::seconds(1),
            true,
        )
        .await
        .expect("stale approval request should park its run");
    let stale_view = fixture
        .approval_service
        .approval(&fixture.principal, stale_requested.approval_id())
        .await
        .expect("stale approval read should succeed")
        .expect("stale approval should remain visible");
    fixture
        .approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: stale_view.id,
                decision: AiApprovalDecision::Approve,
                expected_version: stale_view.row_version,
            },
        )
        .await
        .expect("stale approval should initially be approved");
    fixture.clock.advance_seconds(2);

    let (running, tool_call_id) = seed_running_tool(&fixture).await;
    let (binding, preview) = approval_binding(&fixture, &running, tool_call_id);
    let requested = fixture
        .approval_service
        .request_approval(
            &running,
            binding.clone(),
            preview.clone(),
            fixture.now + Duration::minutes(30),
            true,
        )
        .await
        .expect("approval request should park the current fence");
    assert_eq!(
        requested.lease().state(),
        crate::AiRunState::WaitingApproval
    );
    assert!(matches!(
        fixture.run_service.heartbeat(&running).await,
        Err(AiError::Conflict)
    ));

    let view = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .expect("approval read should succeed")
        .expect("approval should remain visible");
    assert_eq!(view.state, "pending");
    let approved = fixture
        .approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: view.id,
                decision: AiApprovalDecision::Approve,
                expected_version: view.row_version,
            },
        )
        .await
        .expect("recent-MFA approval should succeed");
    assert_eq!(approved.state, "approved");

    let (first_claim, second_claim) = tokio::join!(
        fixture
            .run_service
            .claim_next_approved("approval-resume-worker-a"),
        fixture
            .run_service
            .claim_next_approved("approval-resume-worker-b")
    );
    let mut claims = Vec::new();
    for claim in [first_claim, second_claim] {
        if let Some(claim) = claim.expect("concurrent approved-wait scan should stay safe") {
            claims.push(claim);
        }
    }
    assert_eq!(claims.len(), 1);
    let resumed = claims.pop().expect("one worker should own the handoff");
    assert_eq!(resumed.approval_id(), requested.approval_id());
    assert_eq!(resumed.tool_call_id(), tool_call_id);
    assert_eq!(resumed.lease().attempt_id(), requested.lease().attempt_id());
    assert_eq!(
        resumed.lease().lease_generation(),
        requested.lease().lease_generation()
    );
    assert!(matches!(
        resumed.lease().worker_id(),
        "approval-resume-worker-a" | "approval-resume-worker-b"
    ));
    assert_eq!(resumed.lease().state(), crate::AiRunState::WaitingTool);
    let claimed_approval =
        AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("claimed approval lookup should succeed")
            .expect("claimed approval should remain durable");
    assert_eq!(claimed_approval.state, "resume_claimed");
    let handoff_audits = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("handoff audit lookup should succeed");
    assert_eq!(
        handoff_audits
            .iter()
            .filter(|audit| audit.action == "ai.run.approval_resume_claimed")
            .count(),
        1
    );
    let expired = AiApprovalRecord::find_by_id(&fixture.database, &stale_requested.approval_id().0)
        .await
        .expect("expired approval lookup should succeed")
        .expect("expired approval should remain durable");
    assert_eq!(expired.state, "expired");
    assert_eq!(
        handoff_audits
            .iter()
            .filter(|audit| audit.action == "ai.approval.expired")
            .count(),
        1
    );
    assert!(
        fixture
            .run_service
            .claim_next_approved("approval-racing-worker")
            .await
            .expect("a second approved-wait scan should stay safe")
            .is_none()
    );
    assert!(matches!(
        fixture
            .approval_service
            .consume_approval(
                requested.lease(),
                requested.approval_id(),
                &binding,
                &preview,
            )
            .await,
        Err(AiError::Conflict)
    ));

    let consumed = fixture
        .approval_service
        .consume_approval(resumed.lease(), requested.approval_id(), &binding, &preview)
        .await
        .expect("exact approved binding should consume once");
    assert_eq!(consumed.approval().approval_id(), requested.approval_id());
    assert_eq!(consumed.lease().state(), crate::AiRunState::Running);
    assert!(matches!(
        fixture
            .approval_service
            .consume_approval(
                requested.lease(),
                requested.approval_id(),
                &binding,
                &preview,
            )
            .await,
        Err(AiError::Conflict | AiError::Forbidden)
    ));
    let record = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    assert_eq!(record.state, "consumed");
    assert_eq!(record.consumed_uses, 1);
    assert!(record.consumed_at.is_some());
}

#[tokio::test]
async fn projections_receive_approval_request_witnesses() {
    use crate::{
        AiApprovalSummary, AiApprovalSummaryChangedEvent, AiOrmBackend, AiSessionSummary,
        AiSessionSummaryChangedEvent,
    };
    use graphql_orm::graphql::subscriptions::SubscriptionEvent;
    let fixture = fixture().await;
    let db = &fixture.database;
    db.enable_changed_companion::<AiApprovalSummary>();
    db.enable_changed_companion::<AiSessionSummary>();
    let mut direct = db
        .ensure_event_sender::<SubscriptionEvent<AiApprovalSummaryChangedEvent, AiOrmBackend>>()
        .subscribe();
    let mut parent = db
        .ensure_event_sender::<SubscriptionEvent<AiSessionSummaryChangedEvent, AiOrmBackend>>()
        .subscribe();
    let (requested, _) =
        super::support::request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let approval = direct.try_recv().unwrap();
    assert_eq!(approval.event.id, requested.approval_id().0);
    assert!(approval.event.entity.is_none());
    assert!(std::iter::from_fn(|| parent.try_recv().ok()).any(
        |w| w.event.source_entity.as_deref() == Some("AiApprovalSummary")
            && w.event.id == requested.lease().session_id().0
    ));
}
