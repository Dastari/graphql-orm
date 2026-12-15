//! When an owner may retry a run that closed as `recovery_required` (#1600)
//! or was cancelled (#1586).

use uuid::Uuid;

use super::tests_deleted_purge_parity::PurgeFixture;
use super::tests_retry_after_cancel::FILTERING_CAN_BE_EXCLUDED;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::*;
use crate::{AiRunCancellationService as _, AiRunLease, CancelAiRunInput};

const RUNS: &str = "graphql_orm_ai_runs";
const BUDGETS: &str = "graphql_orm_ai_budget_reservations";

impl PurgeFixture {
    /// Lets the lease of a started run expire and recovers it.
    async fn expire_after_start(&self, lease: &AiRunLease) -> AiRunRecord {
        self.ensure_user_message(lease.session_id().0, lease.run_id().0)
            .await;
        self.set_state(RUNS, lease.run_id().0, "lease_expires_at = 1")
            .await;
        self.run_service.recover_expired_leases().await.unwrap();
        self.run_record(lease.run_id()).await
    }

    /// Starts a run, and one completed call of `risk` when there is one.
    async fn stage_run_with_call(&self, risk: Option<&str>) -> (AiRunLease, Uuid, Option<Uuid>) {
        let (mut lease, budget_id) = self.stage_started_run().await;
        let mut call = None;
        if let Some(risk) = risk {
            let (started, call_id) = self.begin_tool(&lease, budget_id, risk, false).await;
            lease = started;
            self.complete_call(call_id).await;
            call = Some(call_id.0);
        }
        (lease, budget_id, call)
    }

    async fn cancel_through(
        &self,
        database: graphql_orm::db::Database<crate::AiOrmBackend>,
        lease: &AiRunLease,
    ) -> AiRunRecord {
        self.ensure_user_message(lease.session_id().0, lease.run_id().0)
            .await;
        self.cancellation_service(database)
            .request_cancellation(
                &self.principal,
                CancelAiRunInput {
                    session_id: lease.session_id().0,
                    run_id: lease.run_id().0,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap();
        self.run_record(lease.run_id()).await
    }
}

/// A `recovery_required` run is retried only when nothing it did can have
/// changed anything. A consequential call refuses it, and so does a budget
/// reservation that the reader may not see (#1600).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_recovery_required_run_is_retried_only_without_a_possible_effect() {
    let fixture = PurgeFixture::new().await;
    for risk in [Some("high_impact"), Some("read_only"), None] {
        for (budget, reader) in [
            ("committed", "hidden budget"),
            ("committed", "unfiltered"),
            ("released", "unfiltered"),
            ("released", "filtered"),
            ("released", "hidden budget"),
        ] {
            let case = format!("{risk:?}, budget {budget}, {reader}");
            let (lease, budget_id, _) = fixture.stage_run_with_call(risk).await;
            fixture
                .set_state(BUDGETS, budget_id, &format!("state = '{budget}'"))
                .await;
            let run = fixture.expire_after_start(&lease).await;
            assert_eq!(run.state, "recovery_required", "{case}");
            assert_eq!(
                run.error_code.as_deref(),
                Some("lease_expired_after_start"),
                "{case}"
            );
            let policy = HiddenRows::default();
            if reader == "hidden budget" {
                policy.hide("AiBudgetReservationRecord", budget_id);
            }
            let database = if reader == "unfiltered" {
                fixture.database.clone()
            } else {
                policy.guard(&fixture.database)
            };
            let allowed = risk != Some("high_impact")
                && budget == "released"
                && reader == "unfiltered"
                && FILTERING_CAN_BE_EXCLUDED;
            fixture
                .assert_retry(&database, &lease, allowed, &case)
                .await;
        }
    }
}

/// A failure code that needs proof that no provider was asked is refused when
/// the reader may not see a budget reservation of the run (#1600).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_hidden_reservation_prevents_the_retry_of_a_failed_run() {
    let fixture = PurgeFixture::new().await;
    for code in ["provider_pre_transport_failed", "initial_plan_failed"] {
        for (budget, hidden) in [("committed", true), ("released", true), ("released", false)] {
            let case = format!("{code}, budget {budget}, hidden: {hidden}");
            let (lease, budget_id, _) = fixture.stage_run_with_call(None).await;
            fixture
                .set_state(BUDGETS, budget_id, &format!("state = '{budget}'"))
                .await;
            fixture.fail_with(&lease, code).await;
            let policy = HiddenRows::default();
            if hidden {
                policy.hide("AiBudgetReservationRecord", budget_id);
            }
            fixture
                .assert_retry(&policy.guard(&fixture.database), &lease, false, &case)
                .await;
            fixture
                .assert_retry(
                    &fixture.database,
                    &lease,
                    budget == "released" && FILTERING_CAN_BE_EXCLUDED,
                    &case,
                )
                .await;
        }
    }
}

/// A cancelled run whose own evidence covers its current lease generation is
/// decided by that evidence on every database and for every reader: retried
/// without a consequential call, refused after one (#1586).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_cancelled_run_is_retried_from_its_own_evidence() {
    let fixture = PurgeFixture::new().await;
    for risk in [Some("high_impact"), Some("read_only"), None] {
        for reader in ["unfiltered", "filtered", "hidden call"] {
            let case = format!("{risk:?}, {reader}");
            let (lease, _, call) = fixture.stage_run_with_call(risk).await;
            let policy = HiddenRows::default();
            if reader == "hidden call"
                && let Some(call) = call
            {
                policy.hide("AiToolCallRecord", call);
                policy.hide("AiRunStepRecord", call);
            }
            let database = if reader == "unfiltered" {
                fixture.database.clone()
            } else {
                policy.guard(&fixture.database)
            };
            let run = fixture.cancel_through(database.clone(), &lease).await;
            assert_eq!(run.state, "cancelled", "{case}");
            let allowed = risk != Some("high_impact");
            if allowed {
                assert_eq!(run.error_code.as_deref(), Some("owner_cancelled"), "{case}");
            }
            fixture
                .assert_retry(&database, &lease, allowed, &case)
                .await;
        }
    }
}

/// Without evidence that covers the current lease generation, a cancelled run
/// is decided by its tool calls as before: only a reader that no row can be
/// hidden from may allow the retry (#1586).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_cancelled_run_without_current_evidence_keeps_the_rule_of_its_calls() {
    let fixture = PurgeFixture::new().await;
    for evidence in ["missing", "stale"] {
        for risk in [Some("high_impact"), Some("read_only"), None] {
            for reader in ["unfiltered", "filtered"] {
                let case = format!("{evidence}, {risk:?}, {reader}");
                let (lease, _, _) = fixture.stage_run_with_call(risk).await;
                if evidence == "missing" {
                    fixture.forget_effect_evidence(lease.run_id().0).await;
                } else {
                    // A generation that is not the current one, as an attempt
                    // of an older version leaves it.
                    fixture
                        .set_state(
                            RUNS,
                            lease.run_id().0,
                            &format!("effect_free_generation = {}", lease.lease_generation() + 7),
                        )
                        .await;
                }
                let database = if reader == "unfiltered" {
                    fixture.database.clone()
                } else {
                    HiddenRows::default().guard(&fixture.database)
                };
                fixture.cancel_through(database.clone(), &lease).await;
                let allowed = risk != Some("high_impact")
                    && reader == "unfiltered"
                    && FILTERING_CAN_BE_EXCLUDED;
                fixture
                    .assert_retry(&database, &lease, allowed, &case)
                    .await;
            }
        }
    }
}

/// A cancellation and the start of a call both change the run row under its
/// row version, so one of them sees the other. A call started first is
/// recorded and refuses the retry; a call that would start after the
/// cancellation cannot start, and the run stays retryable (#1586).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_cancellation_and_the_start_of_a_call_are_ordered() {
    let fixture = PurgeFixture::new().await;
    for cancel_first in [true, false] {
        let case = format!("cancel first: {cancel_first}");
        let (lease, budget_id) = fixture.stage_started_run().await;
        let filtered = HiddenRows::default().guard(&fixture.database);
        if cancel_first {
            fixture.cancel_through(filtered.clone(), &lease).await;
            assert!(
                fixture
                    .try_begin_tool(&lease, budget_id, "high_impact", false)
                    .await
                    .is_err(),
                "{case}"
            );
            let run = fixture.run_record(lease.run_id()).await;
            assert_eq!(
                run.effect_free_generation,
                Some(lease.lease_generation()),
                "{case}"
            );
            fixture.assert_retry(&filtered, &lease, true, &case).await;
        } else {
            let (started, _) = fixture
                .begin_tool(&lease, budget_id, "high_impact", false)
                .await;
            // The cancellation reads the run after the call started.
            let run = fixture.cancel_through(filtered.clone(), &started).await;
            assert_eq!(run.effect_free_generation, Some(0), "{case}");
            fixture
                .assert_retry(&filtered, &started, false, &case)
                .await;
        }
    }
}

/// An action that a native provider only prepared is still settled as before:
/// the cancellation abandons it and cancels its call. It never ran, so the run
/// stays retryable for every reader (#1586).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_cancelled_native_preparation_is_settled_and_allows_a_retry() {
    let fixture = PurgeFixture::new().await;
    for hidden_candidate in [false, true] {
        let case = format!("hidden candidate: {hidden_candidate}");
        let (lease, budget_id) = fixture.stage_started_run().await;
        // Waiting for an approval: the start records no consequential call.
        let (lease, call_id) = fixture
            .begin_tool(&lease, budget_id, "high_impact", true)
            .await;
        // What a native provider prepared and the worker recorded.
        for table in ["graphql_orm_ai_tool_calls", "graphql_orm_ai_run_steps"] {
            fixture
                .set_state(table, call_id.0, "state = 'approval_prepared'")
                .await;
        }
        AiNativeApprovalCandidateRecord::insert(
            &fixture.database,
            CreateAiNativeApprovalCandidateRecordInput {
                id: call_id.0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                budget_reservation_id: budget_id,
                binding_hash: "a".repeat(64),
                preview_hash: "b".repeat(64),
                protected_preparation: Some(serde_json::json!({"c": "preparation"})),
                protected_control_receipt: None,
                control_receipt_hash: None,
                control_egress_decision_id: None,
                control_egress_manifest_hash: None,
                state: "prepared".to_owned(),
                final_approval_id: None,
                settled_checkpoint_id: None,
                finalized_at: None,
                payload_purged_at: None,
            },
        )
        .await
        .unwrap();
        let policy = HiddenRows::default();
        if hidden_candidate {
            policy.hide("AiNativeApprovalCandidateRecord", call_id.0);
        }
        let filtered = policy.guard(&fixture.database);
        let run = fixture.cancel_through(filtered.clone(), &lease).await;
        assert_eq!(run.error_code.as_deref(), Some("owner_cancelled"), "{case}");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "cancelled", "{case}");
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            candidate.state,
            if hidden_candidate {
                "prepared"
            } else {
                "abandoned"
            },
            "{case}"
        );
        fixture.assert_retry(&filtered, &lease, true, &case).await;
    }
}
