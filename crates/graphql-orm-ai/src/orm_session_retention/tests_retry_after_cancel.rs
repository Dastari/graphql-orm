//! When an owner may retry a cancelled run whose call waited for an approval
//! (#1530, #1559).

use time::Duration;
use uuid::Uuid;

use super::tests_deleted_purge_parity::PurgeFixture;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::*;
use crate::{
    AiError, AiRunCancellationService as _, AiRunDispositionService as _, AiRunId, AiRunLease,
    CancelAiRunInput, RetryAiRunInput,
};

/// SQL Server gives no proof that a row is not hidden.
pub(super) const FILTERING_CAN_BE_EXCLUDED: bool = cfg!(not(feature = "_mssql"));

impl PurgeFixture {
    pub(super) async fn set_state(&self, table: &str, id: Uuid, columns: &str) {
        crate::seeded_rows::execute(
            &self.database,
            &format!("UPDATE {table} SET {columns} WHERE id = '{id}'"),
        )
        .await;
    }

    pub(super) async fn run_record(&self, id: AiRunId) -> AiRunRecord {
        AiRunRecord::find_by_id(&self.database, &id.0)
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn retry_is_allowed(
        &self,
        database: graphql_orm::db::Database<crate::AiOrmBackend>,
        lease: &AiRunLease,
    ) -> bool {
        match self
            .disposition_service(database)
            .retry_run(
                &self.principal,
                RetryAiRunInput {
                    session_id: lease.session_id().0,
                    run_id: lease.run_id().0,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
        {
            Ok(view) => view.retry_run_id.is_some(),
            Err(AiError::RetryRefused(crate::AiRetryRefusalReason::Uncertain)) => false,
            Err(error) => panic!("unexpected retry result: {error:?}"),
        }
    }
}

/// Without the run's own evidence, an unused approval proves that its call
/// never ran, but only to a reader that nothing can be hidden from: both when
/// the owner cancels and when the owner retries. With that evidence the run row
/// decides for every reader (#1586). It makes no difference whether the
/// cancellation closed the call or an earlier attempt did when it gave up.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_unused_approval_allows_a_retry_only_if_no_row_can_be_hidden() {
    let fixture = PurgeFixture::new().await;
    for evidence_kept in [true, false] {
        for given_up in [false, true] {
            for (cancelled_by, consumed) in [
                ("unfiltered", false),
                ("unfiltered", true),
                ("filtered", false),
                ("hidden approval", false),
                ("hidden call", false),
                ("hidden call and step", false),
            ] {
                let case = format!(
                    "evidence kept: {evidence_kept}, given up: {given_up}, {cancelled_by}, \
                     consumed: {consumed}"
                );
                let (requested, call_id, _) = fixture.stage_approval_wait().await;
                let mut lease = requested.lease().clone();
                let approval_id = requested.approval_id().0;
                fixture
                    .ensure_user_message(lease.session_id().0, lease.run_id().0)
                    .await;
                if consumed {
                    fixture
                        .set_state(
                            "graphql_orm_ai_approvals",
                            approval_id,
                            "state = 'consumed', consumed_uses = 1, consumed_at = 1800000000",
                        )
                        .await;
                    for table in ["graphql_orm_ai_tool_calls", "graphql_orm_ai_run_steps"] {
                        fixture
                            .set_state(table, call_id.0, "state = 'executing'")
                            .await;
                    }
                    // The transaction that consumes an approval records that
                    // the run started a consequential call.
                    fixture
                        .set_state(
                            "graphql_orm_ai_runs",
                            lease.run_id().0,
                            "effect_free_generation = 0",
                        )
                        .await;
                }
                if !evidence_kept {
                    fixture.forget_effect_evidence(lease.run_id().0).await;
                }
                if given_up {
                    fixture
                        .set_state(
                            "graphql_orm_ai_runs",
                            lease.run_id().0,
                            if consumed {
                                "state = 'running'"
                            } else {
                                "state = 'waiting_tool'"
                            },
                        )
                        .await;
                    lease = crate::orm_runs::lease_from_record(
                        &fixture.run_record(lease.run_id()).await,
                    )
                    .unwrap();
                    fixture
                        .run_service
                        .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
                        .await
                        .unwrap();
                    let next = fixture
                        .run_service
                        .claim_next("retry-after-cancel-worker")
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(next.run_id(), lease.run_id(), "{case}");
                    fixture.run_service.start(&next).await.unwrap();
                }

                let policy = HiddenRows::default();
                if cancelled_by == "hidden approval" {
                    policy.hide("AiApprovalRecord", approval_id);
                }
                if cancelled_by.starts_with("hidden call") {
                    policy.hide("AiToolCallRecord", call_id.0);
                }
                if cancelled_by == "hidden call and step" {
                    policy.hide("AiRunStepRecord", call_id.0);
                }
                let filtered = policy.guard(&fixture.database);
                let unfiltered = fixture.database.clone();
                let canceller = if cancelled_by == "unfiltered" {
                    unfiltered.clone()
                } else {
                    filtered.clone()
                };
                fixture
                    .cancellation_service(canceller)
                    .request_cancellation(
                        &fixture.principal,
                        CancelAiRunInput {
                            session_id: lease.session_id().0,
                            run_id: lease.run_id().0,
                            client_request_id: Uuid::new_v4(),
                        },
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{case}: {error:?}"));
                // The run's evidence proves that no consequential call started.
                let effect_free = evidence_kept && !consumed;
                let proven_by_rows = cancelled_by == "unfiltered" && FILTERING_CAN_BE_EXCLUDED;
                assert_eq!(
                    fixture
                        .run_record(lease.run_id())
                        .await
                        .error_code
                        .as_deref(),
                    Some(if effect_free || proven_by_rows {
                        "owner_cancelled"
                    } else {
                        "owner_cancelled_effect_uncertain"
                    }),
                    "{case}"
                );

                if effect_free {
                    // Hidden rows do not matter.
                    assert!(fixture.retry_is_allowed(filtered, &lease).await, "{case}");
                    fixture
                        .set_state(
                            "graphql_orm_ai_runs",
                            fixture.queued_retry(&lease).await,
                            "state = 'cancelled', next_attempt_at = NULL",
                        )
                        .await;
                    continue;
                }
                // A reader that cannot exclude hidden rows never allows the retry.
                assert!(!fixture.retry_is_allowed(filtered, &lease).await, "{case}");
                // Once the rows are visible, what the cancellation could not
                // prove still counts.
                assert_eq!(
                    fixture.retry_is_allowed(unfiltered, &lease).await,
                    proven_by_rows && !consumed,
                    "{case}"
                );
                if proven_by_rows && !consumed {
                    // Out of the way of the next claim.
                    fixture
                        .set_state(
                            "graphql_orm_ai_runs",
                            fixture.queued_retry(&lease).await,
                            "state = 'cancelled', next_attempt_at = NULL",
                        )
                        .await;
                }
            }
        }
    }
}

impl PurgeFixture {
    pub(super) async fn queued_retry(&self, lease: &AiRunLease) -> Uuid {
        AiRunRecord::query(self.database.pool())
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .find(|run| run.session_id == lease.session_id().0 && run.state == "queued")
            .expect("the retry should be queued")
            .id
    }
}
