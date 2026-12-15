//! When an owner may retry a failed run that called tools (#1576).

use graphql_orm::db::Database;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use super::tests_deleted_purge_parity::PurgeFixture;
use super::tests_retry_after_cancel::FILTERING_CAN_BE_EXCLUDED;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::*;
use crate::{
    AiApprovalDecision, AiApprovalService as _, AiOrmBackend, AiRunCompletion, AiRunLease,
    AiRunState, AiToolCallId, DecideAiApprovalInput,
};

const RUNS: &str = "graphql_orm_ai_runs";
const CALLS: &str = "graphql_orm_ai_tool_calls";
const STEPS: &str = "graphql_orm_ai_run_steps";
const BUDGETS: &str = "graphql_orm_ai_budget_reservations";

/// Every failure code that can allow a retry.
const RETRYABLE_CODES: [&str; 17] = [
    "provider_session_cleanup_unavailable",
    "provider_budget_denied",
    "provider_pre_transport_failed",
    "agent_rule_budget_exceeded",
    "agent_rule_changed_after_provider",
    "agent_turn_limit_reached",
    "approval_claim_retry_exhausted",
    "provider_unavailable",
    "provider_rate_limited",
    "provider_request_rejected",
    "provider_native_item_rejected",
    "runtime_not_ready",
    "supervised_initial_plan_failed",
    "supervised_initial_plan_phase_invalid",
    "supervised_initial_plan_invalid",
    "initial_plan_failed",
    "initial_plan_phase_invalid",
];

/// Whether a failure code allows a retry only with proof that no provider was
/// asked during the run.
fn needs_dispatch_absence(code: &str) -> bool {
    matches!(
        code,
        "provider_budget_denied" | "provider_pre_transport_failed"
    ) || crate::is_initial_planning_failure_code(code)
}

impl PurgeFixture {
    /// What earlier versions left: nothing on the run says whether a
    /// consequential call was started.
    pub(super) async fn forget_effect_evidence(&self, run_id: Uuid) {
        self.set_state(RUNS, run_id, "effect_free_generation = NULL")
            .await;
    }

    pub(super) async fn complete_call(&self, id: AiToolCallId) {
        for (table, finished) in [(CALLS, "completed_at"), (STEPS, "finished_at")] {
            self.set_state(
                table,
                id.0,
                &format!("state = 'completed', {finished} = 1800000000"),
            )
            .await;
        }
    }

    pub(super) async fn fail_with(&self, lease: &AiRunLease, code: &str) {
        self.ensure_user_message(lease.session_id().0, lease.run_id().0)
            .await;
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(AiRunState::Failed, code, Some(code.to_owned()), None)
                    .unwrap(),
            )
            .await
            .unwrap();
    }

    /// Gives up the attempt and starts the next one.
    async fn next_attempt(&self, lease: &AiRunLease) -> AiRunLease {
        self.run_service
            .schedule_retry(lease, Duration::ZERO, "provider_unavailable")
            .await
            .unwrap();
        let next = self
            .run_service
            .claim_next("failed-run-worker")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.run_id(), lease.run_id());
        self.run_service.start(&next).await.unwrap()
    }

    /// What the terminal event told the owner about a retry.
    pub(super) async fn announced_admission(&self, lease: &AiRunLease) -> String {
        let run_id = lease.run_id().0;
        let events = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            run_id: Some(UuidFilter {
                                eq: Some(run_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(graphql_orm::graphql::errors::OrmPublicError::from)
                })
            })
            .await
            .unwrap();
        let event = events
            .iter()
            .find(|event| event.event_type == "run_failed")
            .expect("the run should have failed");
        crate::orm_runs::open_terminal_event_metadata(&event.event_type, &event.protected_payload)
            .unwrap()
            .expect("a readable terminal event")["failure"]["admission"]
            .as_str()
            .expect("an admission")
            .to_owned()
    }

    /// Retries through `database` and checks the answer, and leaves nothing
    /// queued behind.
    pub(super) async fn assert_retry(
        &self,
        database: &Database<AiOrmBackend>,
        lease: &AiRunLease,
        allowed: bool,
        case: &str,
    ) {
        assert_eq!(
            self.retry_is_allowed(database.clone(), lease).await,
            allowed,
            "{case}"
        );
        if allowed {
            let retry = self.queued_retry(lease).await;
            self.set_state(RUNS, retry, "state = 'cancelled', next_attempt_at = NULL")
                .await;
        }
    }
}

/// The failure code says how the last turn ended, not what an earlier one
/// changed. Every code that can allow a retry refuses it after a consequential
/// call, and allows it without one.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_no_failure_code_allows_a_retry_after_a_consequential_call() {
    let fixture = PurgeFixture::new().await;
    for code in RETRYABLE_CODES {
        for risk in [Some("high_impact"), Some("read_only"), None] {
            let case = format!("{code}, call: {risk:?}");
            let (mut lease, budget_id) = fixture.stage_started_run().await;
            if let Some(risk) = risk {
                let (started, call_id) = fixture.begin_tool(&lease, budget_id, risk, false).await;
                lease = started;
                fixture.complete_call(call_id).await;
            }
            // Some codes also need proof that no provider was asked.
            fixture
                .set_state(BUDGETS, budget_id, "state = 'released'")
                .await;
            fixture.fail_with(&lease, code).await;
            // Proof that no provider was asked needs a reader that no
            // reservation can be hidden from.
            let allowed = risk != Some("high_impact")
                && (FILTERING_CAN_BE_EXCLUDED || !needs_dispatch_absence(code));
            assert_eq!(
                fixture.announced_admission(&lease).await,
                if allowed {
                    "allowed"
                } else {
                    "refused_uncertain"
                },
                "{case}"
            );
            fixture
                .assert_retry(&fixture.database, &lease, allowed, &case)
                .await;
        }
    }
}

/// Every risk except read-only counts, also one this version does not know.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_every_risk_except_read_only_prevents_the_retry_of_a_failed_run() {
    let fixture = PurgeFixture::new().await;
    for (risk, allowed) in [
        ("read_only", true),
        ("proposal", false),
        ("low_risk_write", false),
        ("non_idempotent_write", false),
        ("high_impact", false),
        ("secret", false),
        ("unknown_risk", false),
    ] {
        let (lease, call_id, _) = fixture.stage_executing_tool(risk).await;
        assert_eq!(
            fixture
                .run_record(lease.run_id())
                .await
                .effect_free_generation,
            Some(if allowed { lease.lease_generation() } else { 0 }),
            "{risk}"
        );
        fixture.complete_call(call_id).await;
        fixture.fail_with(&lease, "provider_rate_limited").await;
        fixture
            .assert_retry(&fixture.database, &lease, allowed, risk)
            .await;
    }
}

/// The worker stops between the start and the end of the call. The call stays
/// open, or closes with an unknown outcome when the attempt is given up, and
/// later attempts do not make the run safe again.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_interrupted_call_prevents_the_retry_of_a_failed_run() {
    let fixture = PurgeFixture::new().await;
    for later_attempts in 0..3 {
        for (risk, allowed) in [("high_impact", false), ("read_only", true)] {
            let case = format!("{risk}, later attempts: {later_attempts}");
            let (mut lease, call_id, _) = fixture.stage_executing_tool(risk).await;
            for _ in 0..later_attempts {
                lease = fixture.next_attempt(&lease).await;
            }
            fixture.fail_with(&lease, "provider_unavailable").await;
            let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(call.state, "recovery_required", "{case}");
            fixture
                .assert_retry(&fixture.database, &lease, allowed, &case)
                .await;
        }
    }
}

/// The run row alone decides, so hidden call rows neither allow a retry after
/// a consequential call nor prevent one without it.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_hidden_calls_do_not_change_the_retry_of_a_failed_run() {
    let fixture = PurgeFixture::new().await;
    for (risk, allowed) in [("high_impact", false), ("read_only", true)] {
        for hidden in [
            &[][..],
            &["AiToolCallRecord"],
            &["AiToolCallRecord", "AiRunStepRecord"],
        ] {
            let case = format!("{risk}, hidden: {hidden:?}");
            let (lease, call_id, _) = fixture.stage_executing_tool(risk).await;
            fixture.complete_call(call_id).await;
            fixture.fail_with(&lease, "provider_rate_limited").await;
            let policy = HiddenRows::default();
            for entity in hidden {
                policy.hide(entity, call_id.0);
            }
            fixture
                .assert_retry(&policy.guard(&fixture.database), &lease, allowed, &case)
                .await;
        }
    }
}

/// A call that waits for its approval cannot have changed anything. It counts
/// from the moment its approval is consumed.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_approved_action_counts_once_its_approval_is_consumed() {
    let fixture = PurgeFixture::new().await;
    for consumed in [false, true] {
        let (requested, call_id, _) = fixture.stage_approval_wait().await;
        let mut lease = requested.lease().clone();
        if consumed {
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
            let (binding, preview) = fixture.approval_binding(&lease, call_id);
            lease = fixture
                .approval_service
                .consume_approval(&lease, requested.approval_id(), &binding, &preview)
                .await
                .unwrap()
                .lease()
                .clone();
        }
        assert_eq!(
            fixture
                .run_record(lease.run_id())
                .await
                .effect_free_generation,
            Some(if consumed {
                0
            } else {
                lease.lease_generation()
            })
        );
        if !consumed {
            // The attempt gives up its wait and the next one fails.
            fixture
                .set_state(RUNS, lease.run_id().0, "state = 'waiting_tool'")
                .await;
            lease = crate::orm_runs::lease_from_record(&fixture.run_record(lease.run_id()).await)
                .unwrap();
            lease = fixture.next_attempt(&lease).await;
        }
        fixture.fail_with(&lease, "provider_rate_limited").await;
        fixture
            .assert_retry(
                &fixture.database,
                &lease,
                !consumed,
                &format!("consumed: {consumed}"),
            )
            .await;
    }
}

/// Runs that failed before the upgrade say nothing themselves. Their tool calls
/// decide, which needs a reader that nothing can be hidden from.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_run_from_before_the_upgrade_is_decided_by_its_calls() {
    let fixture = PurgeFixture::new().await;
    for (risk, harmless) in [
        (Some("high_impact"), false),
        (Some("read_only"), true),
        (None, true),
    ] {
        // Failed before the upgrade, or still running then and failed after.
        for failed_before in [true, false] {
            let case = format!("{risk:?}, failed before: {failed_before}");
            let (mut lease, budget_id) = fixture.stage_started_run().await;
            if let Some(risk) = risk {
                let (started, call_id) = fixture.begin_tool(&lease, budget_id, risk, false).await;
                lease = started;
                fixture.complete_call(call_id).await;
            }
            let run_id = lease.run_id().0;
            if failed_before {
                fixture.fail_with(&lease, "provider_rate_limited").await;
                fixture.forget_effect_evidence(run_id).await;
            } else {
                fixture.forget_effect_evidence(run_id).await;
                // A new claim must not vouch for the attempt before it.
                lease = fixture.next_attempt(&lease).await;
                assert_eq!(
                    fixture
                        .run_record(lease.run_id())
                        .await
                        .effect_free_generation,
                    None,
                    "{case}"
                );
                fixture.fail_with(&lease, "provider_rate_limited").await;
                assert_eq!(
                    fixture.announced_admission(&lease).await,
                    if harmless && FILTERING_CAN_BE_EXCLUDED {
                        "allowed"
                    } else {
                        "refused_uncertain"
                    },
                    "{case}"
                );
            }
            fixture
                .assert_retry(
                    &HiddenRows::default().guard(&fixture.database),
                    &lease,
                    false,
                    &case,
                )
                .await;
            fixture
                .assert_retry(
                    &fixture.database,
                    &lease,
                    harmless && FILTERING_CAN_BE_EXCLUDED,
                    &case,
                )
                .await;
        }
    }
}

/// A claim carries the evidence over only from the attempt right before it. An
/// older version that claimed the run in between did not keep it.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_attempt_of_an_older_version_ends_the_evidence() {
    let fixture = PurgeFixture::new().await;
    let (lease, _) = fixture.stage_started_run().await;
    assert_eq!(
        fixture
            .run_record(lease.run_id())
            .await
            .effect_free_generation,
        Some(1)
    );
    let lease = fixture.next_attempt(&lease).await;
    assert_eq!(
        fixture
            .run_record(lease.run_id())
            .await
            .effect_free_generation,
        Some(2)
    );
    // An older version claims the run and leaves the column as it was.
    fixture
        .run_service
        .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
        .await
        .unwrap();
    fixture
        .set_state(RUNS, lease.run_id().0, "lease_generation = 3")
        .await;
    let lease = fixture
        .run_service
        .claim_next("failed-run-worker")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.lease_generation(), 4);
    assert_eq!(
        fixture
            .run_record(lease.run_id())
            .await
            .effect_free_generation,
        Some(2)
    );
    let lease = fixture.run_service.start(&lease).await.unwrap();
    fixture.fail_with(&lease, "provider_rate_limited").await;
    fixture
        .assert_retry(
            &HiddenRows::default().guard(&fixture.database),
            &lease,
            false,
            "older version in between",
        )
        .await;
}

/// A restore keeps the answer for runs that had failed, and does not turn an
/// interrupted one into a retryable one.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_restore_keeps_the_retry_decision_of_failed_runs() {
    let fixture = PurgeFixture::new().await;
    let mut failed = Vec::new();
    for (risk, allowed) in [("high_impact", false), ("read_only", true)] {
        let (lease, call_id, _) = fixture.stage_executing_tool(risk).await;
        fixture.complete_call(call_id).await;
        fixture.fail_with(&lease, "provider_rate_limited").await;
        failed.push((risk, lease, allowed));
    }
    let (interrupted, _, _) = fixture.stage_executing_tool("high_impact").await;
    fixture
        .ensure_user_message(interrupted.session_id().0, interrupted.run_id().0)
        .await;
    crate::OrmAiRuntimeRecoveryService::new(fixture.database.clone(), fixture.clock.clone())
        .reconcile_restore(
            &crate::OrmAiRestoreFactCollector::new(fixture.database.clone()),
            crate::runtime::ai_schema_module_fingerprint().unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.run_record(interrupted.run_id()).await.state,
        "recovery_required"
    );
    fixture
        .assert_retry(&fixture.database, &interrupted, false, "interrupted")
        .await;
    for (risk, lease, allowed) in failed {
        fixture
            .assert_retry(&fixture.database, &lease, allowed, risk)
            .await;
    }
}
