use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use crate::persistence::{AiApprovalRecord, AiRunRecord, AiToolCallRecord, UpdateAiRunRecordInput};
use crate::{
    AiApprovalDecision, AiApprovalService as _, AiError, AiRequestedApproval, AiScope,
    AiToolCallId, DecideAiApprovalInput, RevokeAiApprovalInput,
};

use super::support::{
    Fixture, Protection, Resolver, fixture, fixture_on, other_tenant_principal, request_wait,
};

pub(super) struct AllowSessions;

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
            provider_tool_id: None,
            provider_tool_fingerprint: None,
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
async fn lease_recovery_returns_a_claimed_but_unconsumed_approval() {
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
    // #1592: nothing was used, so the approval is offered again.
    assert_eq!(report.requeued, 1, "{report:?}");
    assert_eq!(report.recovery_required, 0, "{report:?}");
    assert_eq!(
        approval_state(&fixture, requested.approval_id()).await,
        "approved"
    );
    let again = fixture
        .run_service
        .claim_next_approved("next-worker")
        .await
        .expect("approved claim should succeed")
        .expect("the returned approval should be handed off again");
    assert_eq!(again.approval_id(), requested.approval_id());
    assert_eq!(
        again.lease().lease_generation(),
        claim.lease().lease_generation()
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
