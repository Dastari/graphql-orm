use std::sync::Arc;

use agql_auth::{AuthPrincipal, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::Duration;
use uuid::Uuid;

use super::tests_support::{
    Fixture, Protection, Resolver, WaitPolicy, approval_binding, approved_wait, fixture,
    fixture_with_wait_policy, request_wait,
};
use super::{AiApprovalWaitReconciliationLimits, OrmAiApprovalWaitReconciliationService};
use crate::persistence::{
    AiApprovalRecord, AiAuditEventRecord, AiInboxEventRecord, AiRunAttemptOutcomeRecord,
    AiRunRecord, AiRunRecordWhereInput, AiRunStepRecord, AiSessionEventRecord,
    AiSessionEventRecordWhereInput, AiToolCallRecord, UpdateAiApprovalRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{
    AiApprovalBinding, AiApprovalDecision, AiApprovalId, AiApprovalService,
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiError, AiRunId, AiScope,
    DecideAiApprovalInput, RevokeAiApprovalInput,
};

#[tokio::test]
async fn reconciliation_preserves_live_wait_consumption_and_heartbeat() {
    let mut fixture = fixture().await;
    let host_limit = graphql_orm::graphql::orm::PaginationConfig::explicit_only(1);
    fixture
        .reconciliation_service
        .database
        .set_pagination_config(host_limit);
    fixture
        .reconciliation_service
        .host_database
        .set_pagination_config(host_limit);
    fixture.reconciliation_service.limits =
        AiApprovalWaitReconciliationLimits::new(Duration::minutes(5), Duration::days(3_650), 256)
            .unwrap();
    let (requested, tool_call_id) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
    let report = fixture
        .reconciliation_service
        .reconcile_waits("observer")
        .await
        .unwrap();
    assert_eq!(report.still_waiting, 1);
    assert_eq!(
        fixture
            .reconciliation_service
            .database()
            .pagination_config(),
        host_limit
    );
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
        .unwrap();
    let (binding, preview) = approval_binding(&fixture, requested.lease(), tool_call_id);
    let consumed = fixture
        .approval_service
        .consume_approval(
            requested.lease(),
            requested.approval_id(),
            &binding,
            &preview,
        )
        .await
        .expect("valid waits retain their original fence");
    // Heartbeats accept leased/running claims; consumption returns the resumed
    // running fence derived from the unchanged approval-wait lease.
    fixture
        .run_service
        .heartbeat(consumed.lease())
        .await
        .expect("the resumed worker can still heartbeat after reconciliation");
}

#[tokio::test]
async fn an_unresolvable_wait_rotates_and_does_not_block_a_denied_wait() {
    for (expired, expired_lease) in [(true, false), (false, false), (false, true)] {
        let fixture = fixture().await;
        let (first, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        let (second, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        let left = AiRunRecord::find_by_id(&fixture.database, &first.lease().run_id().0)
            .await
            .unwrap()
            .unwrap();
        let right = AiRunRecord::find_by_id(&fixture.database, &second.lease().run_id().0)
            .await
            .unwrap()
            .unwrap();
        let (bad, denied) = if (left.created_at, left.id) < (right.created_at, right.id) {
            (first, second)
        } else {
            (second, first)
        };
        let view = fixture
            .approval_service
            .approval(&fixture.principal, denied.approval_id())
            .await
            .unwrap()
            .unwrap();
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Deny,
                    expected_version: view.row_version,
                },
            )
            .await
            .unwrap();
        let mut reference = fixture.principal.reference();
        if expired {
            reference.expires_at = Some(fixture.now - Duration::seconds(1));
        } else {
            reference.subject = "unresolvable-owner".into();
        }
        AiRunRecord::update_by_id(
            &fixture.database,
            &bad.lease().run_id().0,
            UpdateAiRunRecordInput {
                principal_reference: Some(serde_json::to_value(reference).unwrap()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut host = fixture.database.clone();
        host.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
        let reconciler = OrmAiApprovalWaitReconciliationService::new(
            host,
            fixture.run_service.clone(),
            Arc::new(Resolver {
                principal: fixture.principal.clone(),
                clock: fixture.clock.clone(),
            }),
            Arc::new(WaitPolicy { may_continue: true }),
            Arc::new(Protection(fixture.scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            fixture.clock.clone(),
        )
        .with_limits(
            AiApprovalWaitReconciliationLimits::new(Duration::minutes(5), Duration::days(3_650), 1)
                .unwrap(),
        );
        if expired_lease {
            fixture.clock.advance_seconds(3_601);
        }
        let before = AiRunRecord::find_by_id(&fixture.database, &bad.lease().run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert!(reconciler.reconcile_waits("first").await.is_ok());
        let after = AiRunRecord::find_by_id(&fixture.database, &before.id)
            .await
            .unwrap()
            .unwrap();
        if expired_lease {
            assert!(after.recovery_examined_at > 0);
            // Simulate a restarted reconciler: durable failed-candidate order survives it.
            *reconciler.scan_cursor.lock().unwrap() = None;
        } else {
            assert_eq!(
                after.row_version, before.row_version,
                "even a failed candidate keeps its active worker fence"
            );
        }
        let next = reconciler.reconcile_waits("next").await.unwrap();
        assert_eq!(next.cancelled_denied, 1);
    }
}

#[tokio::test]
async fn approval_wait_reconciliation_leaves_current_waits_parked_and_cancels_denials_once() {
    let fixture = fixture().await;
    let (requested, tool_call_id) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
    let waiting = fixture
        .reconciliation_service
        .reconcile_waits("approval-wait-observer")
        .await
        .expect("current pending wait should reconcile");
    assert_eq!(waiting.still_waiting, 1, "{waiting:?}");
    assert_eq!(waiting.cancelled_denied, 0);
    fixture.clock.advance_seconds(3_601);
    let waiting_after_lease_expiry = fixture
        .reconciliation_service
        .reconcile_waits("approval-wait-observer-after-expiry")
        .await
        .expect("valid wait should remain parked without a heartbeat");
    assert_eq!(waiting_after_lease_expiry.still_waiting, 1);
    fixture
        .run_service
        .recover_expired_leases()
        .await
        .expect("generic recovery should exclude live approval waits");
    let parked = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .expect("parked run lookup should succeed")
        .expect("parked run should remain durable");
    assert_eq!(parked.state, "waiting_approval");

    let view = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .expect("pending approval read should succeed")
        .expect("pending approval should remain visible");
    fixture
        .approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: view.id,
                decision: AiApprovalDecision::Deny,
                expected_version: view.row_version,
            },
        )
        .await
        .expect("approval denial should persist");

    let first = fixture.reconciliation_service.clone();
    let second = fixture.reconciliation_service.clone();
    let (first_report, second_report) = tokio::join!(
        first.reconcile_waits("approval-wait-worker-a"),
        second.reconcile_waits("approval-wait-worker-b")
    );
    let first_report = first_report.expect("first concurrent reconciler should stay safe");
    let second_report = second_report.expect("second concurrent reconciler should stay safe");
    assert_eq!(
        first_report.cancelled_denied + second_report.cancelled_denied,
        1
    );

    let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .expect("cancelled run lookup should succeed")
        .expect("cancelled run should remain durable");
    assert_eq!(run.state, "cancelled");
    assert!(run.lease_owner.is_none());
    assert!(run.lease_expires_at.is_none());
    assert_eq!(run.error_code.as_deref(), Some("approval_denied"));
    let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
        .await
        .expect("cancelled tool-call lookup should succeed")
        .expect("cancelled tool call should remain durable");
    assert_eq!(call.state, "approval_denied");
    assert!(call.completed_at.is_some());
    let step = AiRunStepRecord::find_by_id(&fixture.database, &tool_call_id.0)
        .await
        .expect("cancelled run-step lookup should succeed")
        .expect("cancelled run step should remain durable");
    assert_eq!(step.state, "approval_denied");
    assert_eq!(step.error_code.as_deref(), Some("approval_denied"));
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("denied approval lookup should succeed")
        .expect("denied approval should remain durable");
    assert_eq!(approval.state, "denied");

    let (events, inbox_events, audits, outcomes) = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let events = tx
                    .query::<AiSessionEventRecord>()
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let audits = tx
                    .query::<AiAuditEventRecord>()
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let inbox_events = tx
                    .query::<AiInboxEventRecord>()
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let outcomes = tx
                    .query::<AiRunAttemptOutcomeRecord>()
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((events, inbox_events, audits, outcomes))
            })
        })
        .await
        .expect("reconciliation facts should be readable");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "approval_wait_reconciled")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "run_cancelled")
            .count(),
        1
    );
    assert_eq!(
        inbox_events
            .iter()
            .filter(|event| event.event_type == "run_cancelled")
            .count(),
        1
    );
    assert_eq!(
        audits
            .iter()
            .filter(|audit| {
                audit.action == "ai.run.approval_wait_reconcile"
                    && audit.reason_code == "approval_denied"
            })
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| {
                outcome.run_id == requested.lease().run_id().0
                    && outcome.outcome_code == "approval_denied"
            })
            .count(),
        1
    );
    assert!(
        fixture
            .run_service
            .claim_next_approved("approval-wait-resume-probe")
            .await
            .expect("resume probe should remain safe")
            .is_none()
    );
}

#[tokio::test]
async fn approval_wait_reconciliation_expires_stale_pending_authority() {
    let fixture = fixture().await;
    let (requested, tool_call_id) =
        request_wait(&fixture, fixture.now + Duration::seconds(1)).await;
    fixture.clock.advance_seconds(2);
    let report = fixture
        .reconciliation_service
        .reconcile_waits("approval-expiry-worker")
        .await
        .expect("expired pending wait should reconcile");
    assert_eq!(report.cancelled_expired, 1);
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("expired approval lookup should succeed")
        .expect("expired approval should remain durable");
    assert_eq!(approval.state, "expired");
    let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
        .await
        .expect("expired call lookup should succeed")
        .expect("expired call should remain durable");
    assert_eq!(call.state, "approval_expired");
    let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .expect("expired run lookup should succeed")
        .expect("expired run should remain durable");
    assert_eq!(run.state, "cancelled");
    assert_eq!(run.error_code.as_deref(), Some("approval_expired"));
}

#[tokio::test]
async fn approval_wait_reconciliation_cancels_revoked_authority() {
    let fixture = fixture().await;
    let (requested, tool_call_id) =
        request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let pending = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .expect("pending approval read should succeed")
        .expect("pending approval should remain visible");
    let approved = fixture
        .approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: pending.id,
                decision: AiApprovalDecision::Approve,
                expected_version: pending.row_version,
            },
        )
        .await
        .expect("approval should persist");
    fixture
        .approval_service
        .revoke_approval(
            &fixture.principal,
            RevokeAiApprovalInput {
                id: approved.id,
                expected_version: approved.row_version,
            },
        )
        .await
        .expect("revocation should persist");
    let report = fixture
        .reconciliation_service
        .reconcile_waits("approval-revocation-worker")
        .await
        .expect("revoked wait should reconcile");
    assert_eq!(report.cancelled_revoked, 1);
    let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .expect("revoked run lookup should succeed")
        .expect("revoked run should remain durable");
    assert_eq!(run.state, "cancelled");
    assert_eq!(run.error_code.as_deref(), Some("approval_revoked"));
    let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
        .await
        .expect("revoked call lookup should succeed")
        .expect("revoked call should remain durable");
    assert_eq!(call.state, "approval_revoked");
}

#[tokio::test]
async fn approval_wait_reconciliation_enforces_the_deployment_cutoff() {
    let fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    fixture.clock.advance_seconds(2);
    let reconciler = fixture.reconciliation_service.clone().with_limits(
        AiApprovalWaitReconciliationLimits::new(Duration::minutes(5), Duration::seconds(1), 16)
            .expect("cutoff test limits should validate"),
    );
    let report = reconciler
        .reconcile_waits("approval-cutoff-worker")
        .await
        .expect("deployment-cutoff wait should reconcile");
    assert_eq!(report.cancelled_expired, 1);
    let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .expect("cutoff run lookup should succeed")
        .expect("cutoff run should remain durable");
    assert_eq!(run.state, "cancelled");
    assert_eq!(run.error_code.as_deref(), Some("approval_wait_cutoff"));
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("cutoff approval lookup should succeed")
        .expect("cutoff approval should remain durable");
    assert_eq!(approval.state, "expired");
}

#[tokio::test]
async fn approval_wait_reconciliation_applies_current_scope_policy_without_resuming() {
    let fixture = fixture_with_wait_policy(false).await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let report = fixture
        .reconciliation_service
        .reconcile_waits("approval-policy-worker")
        .await
        .expect("policy-cancelled wait should reconcile");
    assert_eq!(report.cancelled_policy, 1, "{report:?}");
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("policy-expired approval lookup should succeed")
        .expect("policy-expired approval should remain durable");
    assert_eq!(approval.state, "expired");
    let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .expect("policy-cancelled run lookup should succeed")
        .expect("policy-cancelled run should remain durable");
    assert_eq!(run.state, "cancelled");
    assert_eq!(
        run.error_code.as_deref(),
        Some("approval_wait_policy_cancelled")
    );
}

#[tokio::test]
async fn approval_wait_reconciliation_closes_malformed_linkage_without_touching_authority() {
    let fixture = fixture().await;
    let (requested, tool_call_id) =
        request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let run_id = requested.lease().run_id().0;
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            latest_checkpoint_id: Some(None),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("test should remove the checkpoint linkage atomically");

    let report = fixture
        .reconciliation_service
        .reconcile_waits("approval-recovery-worker")
        .await
        .expect("malformed approval wait should close for recovery");
    assert_eq!(report.recovery_required, 1);
    let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
        .await
        .expect("recovery run lookup should succeed")
        .expect("recovery run should remain durable");
    assert_eq!(run.state, "recovery_required");
    assert_eq!(
        run.error_code.as_deref(),
        Some("approval_wait_linkage_invalid")
    );
    // The run left its wait for good, so its approval closes with it and
    // can no longer be approved into a stranded handoff.
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("closed approval lookup should succeed")
        .expect("closed approval should remain durable");
    assert_eq!(approval.state, "expired");
    assert_eq!(approval.consumed_uses, 0);
    let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
        .await
        .expect("untouched call lookup should succeed")
        .expect("untouched call should remain durable");
    assert_eq!(call.state, "waiting_approval");
    assert!(call.completed_at.is_none());
}

/// Rewrites a parked wait as a pre-0.130.0 release would have stored it
/// for a delegated or sessionless credential: the run and its approval are
/// bound to that credential's reference.
async fn store_legacy_delegated_wait(
    fixture: &Fixture,
    run_id: AiRunId,
    approval_id: AiApprovalId,
    reference: &PrincipalReference,
) {
    let encoded = serde_json::to_value(reference).unwrap();
    let fingerprint = AiApprovalBinding::principal_fingerprint(reference);
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiRunRecord>(
                    &run_id.0,
                    UpdateAiRunRecordInput {
                        principal_reference: Some(encoded),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                tx.update_by_id::<AiApprovalRecord>(
                    &approval_id.0,
                    UpdateAiApprovalRecordInput {
                        principal_reference_fingerprint: Some(fingerprint),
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
}

async fn assert_delegated_wait_closed(
    fixture: &Fixture,
    kind: &str,
    run_id: AiRunId,
    approval_id: AiApprovalId,
    tool_call_id: Uuid,
) {
    let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
    let run = AiRunRecord::find_by_id(&fixture.database, &run_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, "cancelled", "{kind}");
    assert_eq!(run.error_code.as_deref(), Some(code), "{kind}");
    assert!(run.lease_owner.is_none() && run.lease_expires_at.is_none());
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval.state, "expired", "{kind}");
    assert_eq!(approval.consumed_uses, 0, "{kind} approval never consumed");
    assert!(approval.consumed_at.is_none());
    let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.state, "approval_expired", "{kind}");
    assert!(call.protected_result.is_none(), "{kind} tool never ran");
    let events = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiSessionEventRecord>()
                    .filter(AiSessionEventRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(run.session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .unwrap();
    // No content-protection policy is resolved for the delegated wait,
    // so only the content-free canonical terminal event is written.
    assert!(
        !events
            .iter()
            .any(|event| event.event_type == "approval_wait_reconciled"),
        "{kind}"
    );
    let terminal = events
        .iter()
        .find(|event| event.event_type == "run_cancelled")
        .expect("canonical terminal event");
    let metadata = crate::orm_runs::open_terminal_event_metadata(
        &terminal.event_type,
        &terminal.protected_payload,
    )
    .unwrap()
    .unwrap();
    assert_eq!(metadata["failure"]["code"], code, "{kind}");
    assert_eq!(metadata["failure"]["retryable"], false, "{kind}");
    assert!(
        fixture
            .run_service
            .claim_next_approved("delegated-resume-probe")
            .await
            .unwrap()
            .is_none()
    );
}

struct UnreachableResolution;
#[async_trait]
impl CurrentPrincipalResolver for UnreachableResolution {
    async fn resolve(&self, _: &PrincipalReference) -> agql_auth::AuthResult<ResolvedPrincipal> {
        panic!("legacy references must not reach the host resolver")
    }
}
struct UnreachableProtection;
#[async_trait]
impl AiContentProtectionPolicyResolver for UnreachableProtection {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        panic!("legacy references must not reach the protection policy")
    }
}

#[tokio::test]
async fn delegated_consumed_wait_requires_recovery_without_host_callbacks() {
    let mut fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
    let reference =
        crate::principal_projection::test_delegated_references(&fixture.principal.reference())
            .pop()
            .unwrap()
            .1;
    store_legacy_delegated_wait(
        &fixture,
        requested.lease().run_id(),
        requested.approval_id(),
        &reference,
    )
    .await;
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &requested.approval_id().0,
        UpdateAiApprovalRecordInput {
            state: Some("consumed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture.reconciliation_service.principal_resolver =
        (Arc::new(UnreachableResolution) as Arc<dyn CurrentPrincipalResolver>).into();
    fixture.reconciliation_service.protection_policy = Arc::new(UnreachableProtection);
    let report = fixture
        .reconciliation_service
        .reconcile_waits("legacy-malformed")
        .await
        .unwrap();
    assert_eq!(report.recovery_required, 1);
    let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, "recovery_required");
}

#[tokio::test]
async fn legacy_delegated_approved_wait_is_never_resumed() {
    let base = fixture().await.principal.reference();
    for (kind, reference) in crate::principal_projection::test_delegated_references(&base) {
        let mut fixture = fixture().await;
        let (_, requested, _, _) = approved_wait(&fixture).await;
        let run_id = requested.lease().run_id();
        let approval_id = requested.approval_id();
        let tool_call = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
            .await
            .unwrap()
            .unwrap()
            .tool_call_id;
        store_legacy_delegated_wait(&fixture, run_id, approval_id, &reference).await;

        assert!(
            fixture
                .run_service
                .claim_next_approved("delegated-resume-worker")
                .await
                .expect("the claim pass stays safe")
                .is_none(),
            "{kind} must not be handed to a worker"
        );
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approval.state, "expired", "{kind}");
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "waiting_approval", "{kind}");

        fixture.reconciliation_service.principal_resolver =
            (Arc::new(UnreachableResolution) as Arc<dyn CurrentPrincipalResolver>).into();
        fixture.reconciliation_service.protection_policy = Arc::new(UnreachableProtection);
        let report = fixture
            .reconciliation_service
            .reconcile_waits("delegated-wait-reconciler")
            .await
            .expect("reconciliation closes the delegated wait");
        assert_eq!(report.cancelled_delegated, 1, "{kind}: {report:?}");
        assert_eq!(report.still_waiting, 0, "{kind}: {report:?}");
        assert_delegated_wait_closed(&fixture, kind, run_id, approval_id, tool_call).await;
    }
}

#[tokio::test]
async fn legacy_delegated_pending_wait_is_closed_without_resolution() {
    let base = fixture().await.principal.reference();
    for (kind, reference) in crate::principal_projection::test_delegated_references(&base) {
        // The wait policy would keep a current wait parked; it is never
        // consulted for a delegated reference.
        let fixture = fixture_with_wait_policy(true).await;
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        let run_id = requested.lease().run_id();
        let approval_id = requested.approval_id();
        store_legacy_delegated_wait(&fixture, run_id, approval_id, &reference).await;
        let report = fixture
            .reconciliation_service
            .reconcile_waits("delegated-wait-reconciler")
            .await
            .expect("reconciliation closes the delegated wait");
        assert_eq!(report.cancelled_delegated, 1, "{kind}: {report:?}");
        assert_eq!(report.still_waiting, 0, "{kind}: {report:?}");
        assert_delegated_wait_closed(&fixture, kind, run_id, approval_id, tool_call_id.0).await;
    }
}
