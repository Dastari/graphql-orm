//! A run that stored its answer is never retried or cancelled, also through a
//! handle that hides the answer's rows (#1606).

use graphql_orm::db::Database;
use uuid::Uuid;

use super::tests_deleted_purge_parity::PurgeFixture;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::orm_runs::{
    PreparedProviderBlock, PreparedProviderOutput, final_output_checkpoint_hash,
};
use crate::{
    AiError, AiOrmBackend, AiRetryRefusalReason, AiRunCancellationService as _, AiRunCompletion,
    AiRunDispositionService as _, AiRunLease, AiRunState, CancelAiRunInput, RetryAiRunInput,
};

const RUNS: &str = "graphql_orm_ai_runs";
const SESSIONS: &str = "graphql_orm_ai_sessions";

/// How an owner's retry of a run ended.
#[derive(Debug, PartialEq, Eq)]
enum Retry {
    Allowed,
    AlreadyAnswered,
    Uncertain,
}

impl PurgeFixture {
    /// Stores the assistant answer of a started run, as a provider turn that
    /// completed does, and returns the renewed lease and the message ID.
    async fn store_answer(&self, lease: &AiRunLease, budget_id: Uuid) -> (AiRunLease, Uuid) {
        self.ensure_user_message(lease.session_id().0, lease.run_id().0)
            .await;
        // The user message above takes the first sequence.
        self.set_state(SESSIONS, lease.session_id().0, "message_head = 1")
            .await;
        let message_id = Uuid::new_v4();
        let response_id = "answered-response";
        let checkpoint_hash = final_output_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            message_id,
            Some(response_id),
            budget_id,
        );
        let protected = serde_json::json!({"protected": true});
        let lease = self
            .run_service
            .append_provider_output(
                lease,
                PreparedProviderOutput {
                    message_id,
                    event_id: Uuid::new_v4(),
                    inbox_event_id: Uuid::new_v4(),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "purge-test".to_owned(),
                    protected_preview: protected.clone(),
                    protected_event: protected.clone(),
                    protected_inbox_event: protected.clone(),
                    blocks: vec![PreparedProviderBlock {
                        id: Uuid::new_v4(),
                        kind: "text".to_owned(),
                        protected_content: protected,
                        byte_count: 4,
                        line_count: 1,
                    }],
                    correlation_id: budget_id.to_string(),
                    provider_response_id: Some(response_id.to_owned()),
                    retained_response_profile: None,
                    budget_reservation_id: budget_id,
                    checkpoint_hash,
                    expected_owner_principal_kind: "user".to_owned(),
                    expected_owner_subject: self.principal.subject().to_owned(),
                    expected_scope_kind: self.scope.kind.clone(),
                    expected_scope_id: self.scope.id.clone(),
                    expected_tenant_id: self.scope.tenant_id.clone(),
                },
            )
            .await
            .unwrap();
        (lease, message_id)
    }

    /// Retries through `database`, and closes an admitted retry again so the
    /// next case starts from a clean queue.
    async fn retry_through(&self, database: Database<AiOrmBackend>, lease: &AiRunLease) -> Retry {
        let result = self
            .disposition_service(database)
            .retry_run(
                &self.principal,
                RetryAiRunInput {
                    session_id: lease.session_id().0,
                    run_id: lease.run_id().0,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await;
        match result {
            Ok(view) => {
                assert!(view.retry_run_id.is_some());
                let retry = self.queued_retry(lease).await;
                self.set_state(RUNS, retry, "state = 'cancelled', next_attempt_at = NULL")
                    .await;
                Retry::Allowed
            }
            Err(AiError::RetryRefused(AiRetryRefusalReason::AlreadyAnswered)) => {
                Retry::AlreadyAnswered
            }
            Err(AiError::RetryRefused(AiRetryRefusalReason::Uncertain)) => Retry::Uncertain,
            Err(error) => panic!("unexpected retry result: {error:?}"),
        }
    }
}

/// A policy that hides the stored answer: its message, the checkpoint that
/// records it (same ID), and the blocks are left visible, as a filter on
/// messages and checkpoints alone would.
fn hiding_the_answer(message_id: Uuid) -> HiddenRows {
    let policy = HiddenRows::default();
    policy.hide("AiMessageRecord", message_id);
    policy.hide("AiRunCheckpointRecord", message_id);
    policy
}

/// A run that failed after it stored its answer is refused as already
/// answered by every reader, including one that cannot see the answer, and
/// the failure event says so (#1606).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_failed_run_that_stored_its_answer_is_not_retried() {
    let fixture = PurgeFixture::new().await;
    for closer in ["unfiltered", "answer hidden"] {
        let (lease, budget_id) = fixture.stage_started_run().await;
        let (lease, message_id) = fixture.store_answer(&lease, budget_id).await;
        let run = fixture.run_record(lease.run_id()).await;
        assert_eq!(
            run.assistant_output_generation,
            Some(lease.lease_generation()),
            "{closer}"
        );
        let policy = hiding_the_answer(message_id);
        let database = if closer == "unfiltered" {
            fixture.database.clone()
        } else {
            policy.guard(&fixture.database)
        };
        // The worker stops after the answer, before the run completes.
        crate::OrmAiRunService::new(database, fixture.clock.clone(), test_run_limits())
            .finish(
                &lease,
                AiRunCompletion::new(
                    AiRunState::Failed,
                    "provider_unavailable",
                    Some("provider_unavailable".to_owned()),
                    None,
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            fixture.announced_admission(&lease).await,
            "refused_already_answered",
            "{closer}"
        );
        for reader in ["unfiltered", "filtered", "answer hidden"] {
            let case = format!("closed {closer}, read {reader}");
            let database = match reader {
                "unfiltered" => fixture.database.clone(),
                "filtered" => HiddenRows::default().guard(&fixture.database),
                _ => policy.guard(&fixture.database),
            };
            assert_eq!(
                fixture.retry_through(database, &lease).await,
                Retry::AlreadyAnswered,
                "{case}"
            );
        }
    }
}

/// A run that stored its answer cannot be cancelled through a handle that
/// hides the answer either, so no cancelled run hides an answer from a retry
/// (#1606).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_run_that_stored_its_answer_is_not_cancelled() {
    let fixture = PurgeFixture::new().await;
    for reader in ["unfiltered", "answer hidden"] {
        let (lease, budget_id) = fixture.stage_started_run().await;
        let (lease, message_id) = fixture.store_answer(&lease, budget_id).await;
        let database = if reader == "unfiltered" {
            fixture.database.clone()
        } else {
            hiding_the_answer(message_id).guard(&fixture.database)
        };
        let cancelled = fixture
            .cancellation_service(database.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id: lease.session_id().0,
                    run_id: lease.run_id().0,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await;
        assert!(
            matches!(cancelled, Err(AiError::Conflict)),
            "{reader}: {cancelled:?}"
        );
        let run = fixture.run_record(lease.run_id()).await;
        assert_eq!(run.state, "running", "{reader}");
        assert_eq!(run.cancellation_request_id, None, "{reader}");
        // The worker still completes the answered run.
        fixture
            .run_service
            .finish(
                &lease,
                AiRunCompletion::new(AiRunState::Completed, "completed", None, None).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            fixture.run_record(lease.run_id()).await.state,
            "completed",
            "{reader}"
        );
    }
}

/// A run without the record on its row, because an earlier version stored the
/// answer, keeps the earlier rule: the answer is found by the messages the
/// reader can see (#1606).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_answer_stored_by_an_earlier_version_is_found_by_its_message() {
    let fixture = PurgeFixture::new().await;
    let (lease, budget_id) = fixture.stage_started_run().await;
    let (lease, message_id) = fixture.store_answer(&lease, budget_id).await;
    fixture
        .set_state(RUNS, lease.run_id().0, "assistant_output_generation = NULL")
        .await;
    fixture.fail_with(&lease, "provider_unavailable").await;
    for (reader, expected) in [
        ("unfiltered", Retry::AlreadyAnswered),
        ("filtered", Retry::AlreadyAnswered),
        ("answer hidden", Retry::Allowed),
    ] {
        let database = match reader {
            "unfiltered" => fixture.database.clone(),
            "filtered" => HiddenRows::default().guard(&fixture.database),
            _ => hiding_the_answer(message_id).guard(&fixture.database),
        };
        assert_eq!(
            fixture.retry_through(database, &lease).await,
            expected,
            "{reader}"
        );
    }
}

/// The run limits of the parity fixture.
fn test_run_limits() -> crate::AiRunServiceLimits {
    crate::AiRunServiceLimits::new(time::Duration::hours(1), time::Duration::hours(1), 16, 2, 8)
        .and_then(|limits| limits.with_lease_recovery_grace(time::Duration::ZERO))
        .unwrap()
}
