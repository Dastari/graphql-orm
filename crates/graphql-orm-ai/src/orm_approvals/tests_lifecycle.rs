use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use super::tests_support::{
    Fixture, Protection, Resolver, approval_binding, fixture, fixture_on, other_tenant_principal,
    request_wait, seed_running_tool,
};
use super::{
    AI_APPROVAL_LIFETIME_CEILING, AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME, AiApprovalServiceLimits,
    AiRequestedApproval,
};
use crate::persistence::{
    AiApprovalRecord, AiAuditEventRecord, AiInboxEventRecord, AiInboxEventRecordWhereInput,
    AiRunRecord, AiToolCallRecord, UpdateAiApprovalRecordInput, UpdateAiRunRecordInput,
};
use crate::{
    AiApprovalDecision, AiApprovalService, AiError, AiScope, AiSessionId, AiToolCallId,
    DecideAiApprovalInput, RevokeAiApprovalInput,
};

struct AllowSessions;

#[async_trait]
impl crate::AiAccessPolicy for AllowSessions {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: crate::AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("approval-exit-test", "v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: crate::AiSessionId,
        _action: crate::AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("approval-exit-test", "v1")
    }
}

/// Adds a second call of the same run waiting on its own pending approval.
async fn add_second_waiting_approval(
    fixture: &Fixture,
    requested: &AiRequestedApproval,
    first_call: AiToolCallId,
) -> Uuid {
    let call = AiToolCallRecord::find_by_id(&fixture.database, &first_call.0)
        .await
        .unwrap()
        .unwrap();
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .unwrap()
        .unwrap();
    let call_id = Uuid::new_v4();
    let approval_id = Uuid::new_v4();
    AiToolCallRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiToolCallRecordInput {
            id: call_id,
            run_id: call.run_id,
            provider_call_key: format!("second-{call_id}"),
            provider_call_id: format!("second-{call_id}"),
            provider_kind: call.provider_kind.clone(),
            provider_model: call.provider_model.clone(),
            provider_response_id: call.provider_response_id.clone(),
            budget_reservation_id: call.budget_reservation_id,
            provider_turn_index: call.provider_turn_index,
            tool_call_index: call.tool_call_index + 1,
            tool_id: call.tool_id.clone(),
            tool_fingerprint: call.tool_fingerprint.clone(),
            execution_provenance: None,
            protected_arguments: None,
            argument_hash: call.argument_hash.clone(),
            protected_result: None,
            protected_result_source: None,
            payload_purged_at: None,
            risk: call.risk.clone(),
            authorization_code: None,
            authorization_policy_version: None,
            authorization_state_digest: None,
            disclosure_schema_fingerprint: None,
            result_classification: None,
            result_egress_decision_id: None,
            result_egress_manifest_hash: None,
            application_audit_ref: None,
            approval_id: Some(approval_id),
            idempotency_key: None,
            correlation_id: None,
            causation_id: None,
            delegation_reference: None,
            lease_generation: call.lease_generation,
            state: "waiting_approval".to_owned(),
            completed_at: None,
        },
    )
    .await
    .expect("second waiting call should insert");
    AiApprovalRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiApprovalRecordInput {
            id: approval_id,
            tool_call_id: call_id,
            session_id: approval.session_id,
            principal_subject: approval.principal_subject.clone(),
            principal_reference_fingerprint: approval.principal_reference_fingerprint.clone(),
            delegated_actor_subject: None,
            delegation_reference: None,
            argument_hash: approval.argument_hash.clone(),
            tool_fingerprint: approval.tool_fingerprint.clone(),
            binding_hash: approval.binding_hash.clone(),
            execution_target_id: approval.execution_target_id.clone(),
            target_schema_fingerprint: approval.target_schema_fingerprint.clone(),
            operation_name: approval.operation_name.clone(),
            operation_document_hash: approval.operation_document_hash.clone(),
            result_projection_fingerprint: approval.result_projection_fingerprint.clone(),
            disclosure_schema_fingerprint: approval.disclosure_schema_fingerprint.clone(),
            policy_version: approval.policy_version.clone(),
            authorization_state_digest: approval.authorization_state_digest.clone(),
            protected_resource_bindings: None,
            protected_action_preview: None,
            payload_purged_at: None,
            action_preview_hash: approval.action_preview_hash.clone(),
            state: "pending".to_owned(),
            recent_mfa_required: false,
            approver_subject: None,
            expires_at: approval.expires_at,
            decided_at: None,
            maximum_uses: 1,
            consumed_uses: 0,
            consumed_at: None,
        },
    )
    .await
    .expect("second pending approval should insert");
    approval_id
}

#[tokio::test]
async fn every_exit_from_an_approval_wait_closes_all_open_approvals_of_the_run() {
    for exit in ["finish_failed", "two_waiting_calls", "cancel", "lease_loss"] {
        let fixture = fixture().await;
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::hours(3)).await;
        let run_id = requested.lease().run_id().0;
        let mut approvals = vec![requested.approval_id().0];
        if exit == "two_waiting_calls" {
            approvals.push(add_second_waiting_approval(&fixture, &requested, tool_call_id).await);
        }
        match exit {
            "finish_failed" | "two_waiting_calls" => fixture
                .run_service
                .finish(
                    requested.lease(),
                    crate::AiRunCompletion::new(
                        crate::AiRunState::Failed,
                        "provider_failed",
                        Some("provider_failed".to_owned()),
                        None,
                    )
                    .expect("completion should validate"),
                )
                .await
                .expect("a waiting run should finish as failed"),
            "cancel" => {
                let cancellation = cancellation_service(&fixture);
                crate::AiRunCancellationService::request_cancellation(
                    &cancellation,
                    &fixture.principal,
                    crate::CancelAiRunInput {
                        session_id: requested.lease().session_id().0,
                        run_id,
                        client_request_id: Uuid::new_v4(),
                    },
                )
                .await
                .expect("the owner should cancel a waiting run");
            }
            _ => {
                // The waiting attempt's lease is lost while it runs again.
                force_run_state(&fixture, run_id, "running").await;
                fixture.clock.advance_seconds(2 * 3_600);
                let report = fixture
                    .run_service
                    .recover_expired_leases()
                    .await
                    .expect("recovery should succeed");
                assert_eq!(report.recovery_required, 1, "{report:?}");
            }
        }
        for approval_id in approvals {
            let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
                .await
                .unwrap()
                .unwrap();
            assert!(
                !matches!(approval.state.as_str(), "pending" | "approved"),
                "exit={exit} left approval {}",
                approval.state
            );
            assert_eq!(approval.consumed_uses, 0);
        }
    }
}

fn cancellation_service(fixture: &Fixture) -> crate::OrmAiRunCancellationService {
    crate::OrmAiRunCancellationService::new(
        fixture.database.clone(),
        Arc::new(AllowSessions),
        Arc::new(Protection(fixture.scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
        Arc::new(Resolver {
            principal: fixture.principal.clone(),
            clock: fixture.clock.clone(),
        }),
        fixture.clock.clone(),
        crate::AiRunCancellationLimits::default(),
        Arc::new(crate::AiRunCancellationHub::default()),
    )
}

async fn approval_state(fixture: &Fixture, id: crate::AiApprovalId) -> String {
    AiApprovalRecord::find_by_id(&fixture.database, &id.0)
        .await
        .unwrap()
        .unwrap()
        .state
}

fn is_run_not_waiting<T: std::fmt::Debug>(result: &Result<T, AiError>) -> bool {
    matches!(
        result,
        Err(AiError::InvalidInput(message)) if message == crate::AI_APPROVAL_RUN_NOT_WAITING
    )
}

#[tokio::test]
async fn a_decision_that_loses_to_a_real_closure_gets_the_stable_refusal() {
    for (closure, approve_first) in [
        ("cancel", false),
        ("finish", false),
        ("cancel", true),
        ("finish", true),
    ] {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(3)).await;
        if approve_first {
            let view = fixture
                .approval_service
                .approval(&fixture.principal, requested.approval_id())
                .await
                .unwrap()
                .unwrap();
            fixture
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
                .expect("a waiting run's approval should be approved");
        }
        // The client reads the approval before the run closes.
        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .unwrap()
            .unwrap();
        if closure == "cancel" {
            crate::AiRunCancellationService::request_cancellation(
                &cancellation_service(&fixture),
                &fixture.principal,
                crate::CancelAiRunInput {
                    session_id: requested.lease().session_id().0,
                    run_id: requested.lease().run_id().0,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .expect("the owner should cancel the waiting run");
        } else {
            fixture
                .run_service
                .finish(
                    requested.lease(),
                    crate::AiRunCompletion::new(
                        crate::AiRunState::Failed,
                        "provider_failed",
                        Some("provider_failed".to_owned()),
                        None,
                    )
                    .unwrap(),
                )
                .await
                .expect("the waiting run should finish");
        }
        assert!(!matches!(
            approval_state(&fixture, requested.approval_id())
                .await
                .as_str(),
            "pending" | "approved" | "resume_claimed"
        ));
        if approve_first {
            let revoked = fixture
                .approval_service
                .revoke_approval(
                    &fixture.principal,
                    RevokeAiApprovalInput {
                        id: view.id,
                        expected_version: view.row_version,
                    },
                )
                .await;
            assert!(is_run_not_waiting(&revoked), "{closure}: {revoked:?}");
        } else {
            for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
                let decided = fixture
                    .approval_service
                    .decide_approval(
                        &fixture.principal,
                        DecideAiApprovalInput {
                            id: view.id,
                            decision,
                            expected_version: view.row_version,
                        },
                    )
                    .await;
                assert!(is_run_not_waiting(&decided), "{closure}: {decided:?}");
            }
        }
    }
}

#[tokio::test]
async fn lease_recovery_closes_a_claimed_but_unconsumed_approval() {
    let fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(3)).await;
    let view = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .unwrap()
        .unwrap();
    fixture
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
        .expect("approval should succeed");
    let claim = fixture
        .run_service
        .claim_next_approved("approved-worker")
        .await
        .expect("approved claim should succeed")
        .expect("the approved wait should be handed off");
    assert_eq!(claim.approval_id(), requested.approval_id());
    assert_eq!(
        approval_state(&fixture, requested.approval_id()).await,
        "resume_claimed"
    );
    // The worker dies before consuming the approval.
    fixture.clock.advance_seconds(2 * 3_600);
    let report = fixture
        .run_service
        .recover_expired_leases()
        .await
        .expect("recovery should succeed");
    assert_eq!(report.recovery_required, 1, "{report:?}");
    assert_eq!(
        approval_state(&fixture, requested.approval_id()).await,
        "expired"
    );
}

#[tokio::test]
async fn malformed_lease_quarantine_closes_the_runs_approvals() {
    let fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(3)).await;
    let run_id = requested.lease().run_id().0;
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiRunRecord>(
                    &run_id,
                    UpdateAiRunRecordInput {
                        state: Some("running".to_owned()),
                        // A checkpoint pointer that names no checkpoint.
                        latest_checkpoint_id: Some(Some(Uuid::new_v4())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .unwrap();
    fixture.clock.advance_seconds(2 * 3_600);
    let report = fixture
        .run_service
        .recover_expired_leases()
        .await
        .expect("recovery should succeed");
    assert_eq!(report.quarantined, 1, "{report:?}");
    let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        run.error_code.as_deref(),
        Some("lease_recovery_state_invalid")
    );
    assert_eq!(
        approval_state(&fixture, requested.approval_id()).await,
        "expired"
    );
}

async fn force_run_state(fixture: &Fixture, run_id: Uuid, state: &'static str) {
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiRunRecord>(
                    &run_id,
                    UpdateAiRunRecordInput {
                        state: Some(state.to_owned()),
                        error_code: Some(Some("approval_wait_linkage_invalid".to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("test run state should commit");
}

#[tokio::test]
async fn an_approval_whose_run_left_its_wait_can_neither_be_approved_nor_strand_claims() {
    let fixture = fixture().await;
    // A row written before the reconciler closed approvals with their run.
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let run_id = requested.lease().run_id().0;
    force_run_state(&fixture, run_id, "recovery_required").await;
    let view = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .expect("approval read should succeed")
        .expect("approval should remain visible");
    // The tenant predicate is checked first: another tenant learns
    // nothing about the run, not even that it closed.
    let other = fixture_on(
        fixture.database.clone(),
        true,
        Some(other_tenant_principal(&fixture.principal)),
    )
    .await;
    let hidden = other
        .approval_service
        .decide_approval(
            &other.principal,
            DecideAiApprovalInput {
                id: view.id,
                decision: AiApprovalDecision::Deny,
                expected_version: view.row_version,
            },
        )
        .await;
    assert!(matches!(hidden, Err(AiError::NotFound)), "{hidden:?}");
    for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
        let refused = fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision,
                    expected_version: view.row_version,
                },
            )
            .await;
        assert!(
            matches!(
                &refused,
                Err(AiError::InvalidInput(message))
                    if message == crate::AI_APPROVAL_RUN_NOT_WAITING
            ),
            "{refused:?}"
        );
    }

    // An approval already approved before its run closed must not fail
    // every later approved claim.
    let (stranded, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let view = fixture
        .approval_service
        .approval(&fixture.principal, stranded.approval_id())
        .await
        .expect("approval read should succeed")
        .expect("approval should remain visible");
    fixture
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
        .expect("a waiting run's approval should be approved");
    force_run_state(&fixture, stranded.lease().run_id().0, "recovery_required").await;
    let claimed = fixture
        .run_service
        .claim_next_approved("approved-claim-worker")
        .await
        .expect("a closed run's approval must not fail the approved claim scan");
    assert!(claimed.is_none());
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &stranded.approval_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval.state, "expired");
}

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

struct AllowTriageAccess;

#[async_trait]
impl crate::AiAccessPolicy for AllowTriageAccess {
    async fn can_access_scope(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: crate::AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("approval-triage-test", "v1")
    }

    async fn can_access_session(
        &self,
        _: &AuthPrincipal,
        _: AiSessionId,
        _: crate::AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("approval-triage-test", "v1")
    }
}

#[tokio::test]
async fn triage_pending_turn_end_unsettles_when_real_approval_is_requested_and_refuses_settle() {
    use crate::{AiSessionSettledOverride, AiSessionTriageService, SettleAiSessionInput};

    let fixture = fixture().await;
    let (lease, tool_call_id) = seed_running_tool(&fixture).await;
    let session_id = lease.session_id();
    let triage = crate::OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriageAccess),
        fixture.clock.clone(),
    );

    let pending = triage
        .settle_session(
            &fixture.principal,
            SettleAiSessionInput {
                session_id: session_id.0,
            },
        )
        .await
        .expect("active running session should record PendingTurnEnd");
    assert!(!pending.settled);
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    // Trigger the real approval request path (OrmAiApprovalService::request_approval ->
    // OrmAiRunService::request_approval_inner -> on_pending_approval).
    let (binding, preview) = approval_binding(&fixture, &lease, tool_call_id);
    let expiry = fixture.now + Duration::minutes(10);
    let requested = fixture
        .approval_service
        .request_approval(&lease, binding, preview, expiry, false)
        .await
        .expect("real approval request should succeed with triage row present");
    assert_eq!(requested.lease().run_id(), lease.run_id());

    let run = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
        .await
        .expect("run lookup")
        .expect("run should exist");
    assert_eq!(run.state, crate::AiRunState::WaitingApproval.as_str());

    let after_approval = triage
        .session_triage(&fixture.principal, session_id)
        .await
        .expect("triage read should succeed")
        .expect("session should remain visible");
    assert!(!after_approval.settled);
    assert_eq!(after_approval.settled_at, None);
    assert_eq!(
        after_approval.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    assert!(after_approval.unsettled_at.is_some());

    // Settling while waiting on a real approval must be refused with Conflict.
    let refused = triage
        .settle_session(
            &fixture.principal,
            SettleAiSessionInput {
                session_id: session_id.0,
            },
        )
        .await
        .expect_err("waiting_approval session must refuse settle");
    assert!(matches!(refused, AiError::Conflict));

    // Verify the inbox recorded the pending_approval auto-unsettle event.
    let events = AiInboxEventRecord::query(fixture.database.pool())
        .filter(AiInboxEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id.0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(20)
        .fetch_all()
        .await
        .expect("inbox events should load");
    assert!(events.iter().any(|event| {
        event.event_type == crate::orm_session_triage::SESSION_TRIAGE_CHANGED_EVENT
            && event.protected_payload.as_ref().is_some_and(|payload| {
                payload["value"]["action"] == "unsettled"
                    && payload["value"]["reason"] == "pending_approval"
            })
    }));
}
