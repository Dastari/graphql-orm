//! Backend-parity tests for the reconciliation queue.
//!
//! The ordering tests assign due times that run against the database's own ID
//! order, so a queue ordered by ID cannot pass.

mod closed_graphs;
mod defects;
mod query_plans;
mod refusals;

use std::sync::Arc;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, FixedClock, SessionContext};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, OrderDirection, OrmSchemaModule, TransactionMode,
};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::super::graph::submission_identity_from_parts;
use super::super::types::{AiOpenAiBackgroundReconciliationLimits, BackgroundSubmissionState};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordOrderByInput, AiProviderWebhookReceiptRecord,
    AiProviderWebhookReceiptRecordOrderByInput, AiRunAttemptRecord, AiRunRecord, AiSessionRecord,
    CreateAiBudgetReservationRecordInput, CreateAiEgressEventRecordInput,
    CreateAiProviderBackgroundSubmissionRecordInput, CreateAiProviderWebhookReceiptRecordInput,
    CreateAiRunAttemptRecordInput, CreateAiRunRecordInput, CreateAiSessionRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

const NOW: i64 = 1_800_000_000;
const SUBMITTED_AT: i64 = NOW - 200;
/// `maximum_retry_delay` of every test service.
const RETRY_DELAY: i64 = 60;
const MAXIMUM_RETRIES: u32 = 8;
const TRANSACTION_RETRIES: usize = 8;
const SUBMISSIONS: &str = "graphql_orm_ai_provider_background_submissions";
const RECEIPTS: &str = "graphql_orm_ai_provider_webhook_receipts";

struct Queue {
    database: Database<AiOrmBackend>,
    #[cfg(not(feature = "sqlite"))]
    #[cfg_attr(
        feature = "postgres",
        expect(dead_code, reason = "held so the container outlives the test")
    )]
    server: crate::durable_database::OwnedServer,
}

#[derive(Clone)]
struct Seeded {
    id: Uuid,
    submission_key: String,
}

/// Times written over a seeded submission. `created_at` is database-assigned,
/// so the columns are set with owned SQL.
struct Times {
    created_at: i64,
    next_attempt_at: Option<i64>,
    deadline: Option<i64>,
}

impl Queue {
    async fn new() -> Self {
        #[cfg(feature = "sqlite")]
        let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        #[cfg(not(feature = "sqlite"))]
        let (server, database) = crate::durable_database::owned_database()
            .await
            .expect("owned database is required for reconciliation ordering");
        let module = crate::AiSchemaModule;
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "ai-background-order-v1",
                "AI background reconciliation order test",
                module.entities(),
            )
            .await
            .expect("AI schema should plan");
        #[cfg(feature = "sqlite")]
        database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .expect("AI schema should apply");
        #[cfg(not(feature = "sqlite"))]
        crate::durable_database::apply_parity_migration(&server, &database, &plan).await;
        crate::orm_runtime_recovery::open_test_epoch(&database).await;
        Self {
            database,
            #[cfg(not(feature = "sqlite"))]
            server,
        }
    }

    async fn execute(&self, sql: &str) {
        #[cfg(not(feature = "_mssql"))]
        {
            use graphql_orm::graphql::orm::WriteBackend as _;
            AiOrmBackend::execute_with_binds(self.database.pool(), sql, &[])
                .await
                .expect("owned test SQL should run");
        }
        #[cfg(feature = "_mssql")]
        crate::durable_database::execute_sql_server_batch(&self.server, sql)
            .await
            .expect("owned test SQL should run");
    }

    fn service(&self, maximum_candidate_scan: usize) -> OrmAiOpenAiBackgroundReconciliationService {
        self.service_at(NOW, maximum_candidate_scan, MAXIMUM_RETRIES)
    }

    /// A new service instance, as another worker or a restart would build.
    fn service_at(
        &self,
        now: i64,
        maximum_candidate_scan: usize,
        maximum_retries: u32,
    ) -> OrmAiOpenAiBackgroundReconciliationService {
        self.service_on(
            self.database.clone(),
            now,
            maximum_candidate_scan,
            maximum_retries,
        )
    }

    fn service_on(
        &self,
        database: Database<AiOrmBackend>,
        now: i64,
        maximum_candidate_scan: usize,
        maximum_retries: u32,
    ) -> OrmAiOpenAiBackgroundReconciliationService {
        let limits = AiOpenAiBackgroundReconciliationLimits::new(
            Duration::seconds(60),
            Duration::seconds(RETRY_DELAY),
            maximum_candidate_scan,
            maximum_retries,
            TRANSACTION_RETRIES,
        )
        .expect("limits should validate");
        let now = OffsetDateTime::from_unix_timestamp(now).expect("test time should be valid");
        OrmAiOpenAiBackgroundReconciliationService::new(
            database,
            Arc::new(FixedClock::new(now)),
            limits,
        )
        .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository)
    }

    /// Seeds one accepted submission with the complete support graph that a
    /// claim and an expiry validate.
    async fn seed(&self) -> Seeded {
        self.seed_for("queue-user").await
    }

    async fn seed_for(&self, owner: &str) -> Seeded {
        let principal = AuthPrincipal::from(
            AuthUser::new(owner.to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        OffsetDateTime::from_unix_timestamp(4_102_444_800)
                            .expect("test expiry should be valid"),
                    ),
                    tenant_id: Some("tenant-queue".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        );
        let principal_reference = serde_json::to_value(principal.reference())
            .expect("principal reference should serialize");
        let subject = principal.subject().to_owned();
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let session_id = Uuid::new_v4();
                    let run_id = Uuid::new_v4();
                    let text = |value: &str| value.to_owned();
                    tx.insert::<AiSessionRecord>(CreateAiSessionRecordInput {
                        execution_selection: None,
                        id: session_id,
                        owner_principal_kind: text("user"),
                        owner_subject: subject.clone(),
                        tenant_id: Some(text("tenant-queue")),
                        scope_kind: text("tenant"),
                        scope_id: text("tenant-queue"),
                        title: text("Reconciliation order test"),
                        title_revision: 0,
                        title_source: text("default"),
                        state: text("active"),
                        stream_head: 0,
                        message_head: 0,
                        last_activity_at: NOW,
                        archived_at: None,
                        deleted_at: None,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    let run = tx
                        .insert::<AiRunRecord>(CreateAiRunRecordInput {
                            effect_free_generation: None,
                            assistant_output_generation: None,
                            recovery_epoch_id: None,
                            execution_selection: None,
                            id: run_id,
                            session_id,
                            input_message_id: Uuid::new_v4(),
                            principal_reference,
                            state: text(AiRunState::WaitingProvider.as_str()),
                            attempt_id: None,
                            lease_owner: None,
                            lease_generation: 1,
                            lease_expires_at: None,
                            lease_heartbeat_at: None,
                            retry_count: 0,
                            next_attempt_at: None,
                            error_code: None,
                            latest_checkpoint_id: None,
                            cancellation_request_id: None,
                            cancellation_requested_at: None,
                            recovery_examined_at: 0,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    let attempt = tx
                        .insert::<AiRunAttemptRecord>(CreateAiRunAttemptRecordInput {
                            run_id,
                            lease_generation: 1,
                            worker_id: text("queue-worker"),
                            claimed_at: SUBMITTED_AT,
                            finished_at: None,
                            provider_response_id: None,
                            outcome_code: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    let attached = tx
                        .compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            crate::orm_runs::exact_state(AiRunState::WaitingProvider.as_str()),
                            UpdateAiRunRecordInput {
                                attempt_id: Some(Some(attempt.id)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(attached, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let budget = tx
                        .insert::<AiBudgetReservationRecord>(CreateAiBudgetReservationRecordInput {
                            budget_counter_ids: serde_json::json!([]),
                            scope_kind: text("tenant"),
                            scope_id: text("tenant-queue"),
                            tenant_id: Some(text("tenant-queue")),
                            principal_kind: text("user"),
                            principal_subject: subject.clone(),
                            session_id,
                            run_id,
                            attempt_id: attempt.id,
                            lease_generation: 1,
                            provider_kind: text("openai"),
                            provider_model: text("queue-model"),
                            reasoning_effort: text("unspecified"),
                            pricing_policy_version: text("queue-pricing-v1"),
                            reserved_input_tokens: 1,
                            reserved_output_tokens: 1,
                            reserved_tool_units: 0,
                            reserved_image_units: 0,
                            reserved_cost_microunits: 1,
                            reserved_runs: 1,
                            actual_input_tokens: None,
                            actual_cached_input_tokens: None,
                            actual_output_tokens: None,
                            actual_tool_units: None,
                            actual_image_units: None,
                            actual_cost_microunits: None,
                            actual_runs: None,
                            idempotency_key: format!("queue:{run_id}"),
                            state: text("uncertain"),
                            expires_at: NOW + 300,
                            reconciled_at: Some(SUBMITTED_AT),
                            settlement_examined_at: 0,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    let egress_decision_id = Uuid::new_v4();
                    let manifest_hash = "b".repeat(64);
                    tx.insert::<AiEgressEventRecord>(CreateAiEgressEventRecordInput {
                        id: egress_decision_id,
                        run_id: Some(run_id),
                        principal_subject: subject,
                        scope_kind: text("tenant"),
                        scope_id: text("tenant-queue"),
                        manifest_hash: manifest_hash.clone(),
                        destination: text("provider"),
                        capability: text("model_inference"),
                        classification: text("internal"),
                        outcome: text("allow"),
                        reason_code: text("allowed"),
                        policy_version: text("egress-v1"),
                        estimated_bytes: 1,
                        estimated_tokens: 1,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    let request_hash = "a".repeat(64);
                    let (submission_key, submission_id) = submission_identity_from_parts(
                        run_id,
                        attempt.id,
                        1,
                        "queue-profile",
                        "queue-model",
                        &request_hash,
                        budget.id,
                        &manifest_hash,
                    );
                    tx.insert::<AiProviderBackgroundSubmissionRecord>(
                        CreateAiProviderBackgroundSubmissionRecordInput {
                            id: submission_id,
                            submission_key: submission_key.clone(),
                            session_id,
                            run_id,
                            attempt_id: attempt.id,
                            lease_generation: 1,
                            provider_kind: text("openai"),
                            provider_profile_id: text("queue-profile"),
                            provider_model: text("queue-model"),
                            maximum_output_tokens: 1,
                            provider_store: Some(true),
                            request_hash,
                            budget_reservation_id: budget.id,
                            egress_decision_id,
                            egress_manifest_hash: manifest_hash,
                            provider_response_id: Some(format!("resp_{}", run_id.simple())),
                            provider_status: Some(text("queued")),
                            state: text(BackgroundSubmissionState::WaitingProvider.as_str()),
                            safe_error_code: None,
                            provider_created_at: Some(SUBMITTED_AT),
                            submitted_at: Some(SUBMITTED_AT),
                            reconciliation_owner: None,
                            reconciliation_generation: 0,
                            reconciliation_lease_expires_at: None,
                            reconciliation_next_attempt_at: None,
                            reconciliation_retry_count: 0,
                            reconciliation_deadline: None,
                            reconciliation_examine_after: 0,
                            reconciliation_failure_kinds: 0,
                            reconciled_at: None,
                            retrieval_egress_decision_id: None,
                            terminal_message_id: None,
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok::<_, OrmPublicError>(Seeded {
                        id: submission_id,
                        submission_key,
                    })
                })
            })
            .await
            .expect("submission graph should seed")
    }

    async fn set_times(&self, seeded: &Seeded, times: Times) {
        let column =
            |value: Option<i64>| value.map_or_else(|| "NULL".to_owned(), |v| v.to_string());
        self.execute(&format!(
            "UPDATE {SUBMISSIONS} SET created_at = {}, reconciliation_next_attempt_at = {}, \
             reconciliation_deadline = {}, row_version = 1 WHERE submission_key = '{}'",
            times.created_at,
            column(times.next_attempt_at),
            column(times.deadline),
            seeded.submission_key,
        ))
        .await;
    }

    /// Seeds `count` submissions and returns them in the database's ID order,
    /// which differs between backends for the same UUIDs.
    async fn seed_in_id_order(&self, count: usize) -> Vec<Seeded> {
        let mut seeded = Vec::with_capacity(count);
        for _ in 0..count {
            seeded.push(self.seed().await);
        }
        let ordered = self
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiProviderBackgroundSubmissionRecord>()
                        .order_by(AiProviderBackgroundSubmissionRecordOrderByInput {
                            id: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .limit(64)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("submissions should query");
        ordered
            .iter()
            .map(|record| {
                seeded
                    .iter()
                    .find(|seeded| seeded.id == record.id)
                    .expect("only seeded submissions exist")
                    .clone()
            })
            .collect()
    }

    async fn submission(&self, id: Uuid) -> AiProviderBackgroundSubmissionRecord {
        AiProviderBackgroundSubmissionRecord::find_by_id(&self.database, &id)
            .await
            .expect("submission lookup should succeed")
            .expect("submission should exist")
    }
}

/// Due offsets and creation offsets, in ascending ID order. The expected queue
/// order is the reverse of the ID order: the longest-due row has the highest
/// ID, and the two rows with one due time are separated by creation time.
const AGAINST_ID_ORDER: [(i64, i64); 4] = [(10, 310), (20, 290), (20, 300), (30, 280)];

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_claims_take_the_longest_due_submission_first() {
    let queue = Queue::new().await;
    let by_id = queue.seed_in_id_order(AGAINST_ID_ORDER.len()).await;
    for (seeded, (due, created)) in by_id.iter().zip(AGAINST_ID_ORDER) {
        queue
            .set_times(
                seeded,
                Times {
                    created_at: NOW - created,
                    next_attempt_at: Some(NOW - due),
                    deadline: Some(NOW + 100),
                },
            )
            .await;
    }
    // Rows with no due time or no deadline never occupy the queue head,
    // wherever a backend sorts NULL.
    for (next_attempt_at, deadline) in [(None, Some(NOW + 100)), (Some(NOW - 100), None)] {
        let seeded = queue.seed().await;
        queue
            .set_times(
                &seeded,
                Times {
                    created_at: NOW - 400,
                    next_attempt_at,
                    deadline,
                },
            )
            .await;
    }

    let service = queue.service(1);
    for expected in by_id.iter().rev() {
        let claim = service
            .claim_next("queue-reconciler")
            .await
            .expect("claim should succeed")
            .expect("a due submission should remain");
        assert_eq!(claim.submission_id(), expected.id);
        assert_eq!(claim.reconciliation_generation(), 1);
    }
    assert!(
        service
            .claim_next("queue-reconciler")
            .await
            .expect("claim should succeed")
            .is_none()
    );
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_expiry_closes_the_oldest_deadline_first() {
    let queue = Queue::new().await;
    let by_id = queue.seed_in_id_order(AGAINST_ID_ORDER.len()).await;
    for (seeded, (due, created)) in by_id.iter().zip(AGAINST_ID_ORDER) {
        queue
            .set_times(
                seeded,
                Times {
                    created_at: NOW - created,
                    next_attempt_at: Some(NOW - 100),
                    deadline: Some(NOW - due),
                },
            )
            .await;
    }
    let without_deadline = queue.seed().await;
    queue
        .set_times(
            &without_deadline,
            Times {
                created_at: NOW - 400,
                next_attempt_at: Some(NOW - 100),
                deadline: None,
            },
        )
        .await;

    // One row per pass makes the order of the passes observable.
    let service = queue.service(1);
    for (closed, expected) in by_id.iter().rev().enumerate() {
        assert_eq!(
            service
                .close_expired()
                .await
                .expect("expiry should succeed"),
            1
        );
        assert_eq!(
            queue.submission(expected.id).await.state,
            "recovery_required",
            "pass {closed} should close the oldest remaining deadline"
        );
    }
    assert_eq!(
        service
            .close_expired()
            .await
            .expect("expiry should succeed"),
        0
    );
    assert_eq!(
        queue.submission(without_deadline.id).await.state,
        "waiting_provider"
    );
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_claim_matches_the_earliest_received_receipt() {
    let queue = Queue::new().await;
    let seeded = queue.seed().await;
    queue
        .set_times(
            &seeded,
            Times {
                created_at: NOW - 300,
                next_attempt_at: Some(NOW - 100),
                deadline: Some(NOW + 100),
            },
        )
        .await;
    let provider_response_id = queue
        .submission(seeded.id)
        .await
        .provider_response_id
        .expect("accepted submission should name its response");
    let receipts = crate::orm_webhooks::with_provider_webhook_receipt_policy(
        queue.database.clone(),
        crate::AiTrustedWorkerEntityFallback::Deny,
    );
    let ordered = receipts
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                for event_id in ["evt_queue_first", "evt_queue_second"] {
                    let (receipt_key, id) =
                        crate::providers::webhook_receipt_identity("queue-profile", event_id);
                    tx.insert::<AiProviderWebhookReceiptRecord>(
                        CreateAiProviderWebhookReceiptRecordInput {
                            id,
                            receipt_key,
                            provider_kind: "openai".to_owned(),
                            provider_profile_id: "queue-profile".to_owned(),
                            provider_event_id: event_id.to_owned(),
                            provider_event_kind: "response_completed".to_owned(),
                            provider_created_at: NOW - 100,
                            provider_response_id: Some(provider_response_id.clone()),
                            run_id: None,
                            attempt_id: None,
                            signature_verified: true,
                            state: "pending_reconciliation".to_owned(),
                            safe_error_code: None,
                            received_at: NOW,
                            processed_at: None,
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                }
                tx.query::<AiProviderWebhookReceiptRecord>()
                    .order_by(AiProviderWebhookReceiptRecordOrderByInput {
                        id: Some(OrderDirection::Asc),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("receipts should insert");
    // The receipt with the higher ID arrived first.
    for (receipt, received_at) in ordered.iter().zip([NOW - 10, NOW - 20]) {
        queue
            .execute(&format!(
                "UPDATE {RECEIPTS} SET received_at = {received_at} WHERE receipt_key = '{}'",
                receipt.receipt_key
            ))
            .await;
    }

    queue
        .service(8)
        .claim_next("queue-reconciler")
        .await
        .expect("claim should succeed")
        .expect("the submission should be due");

    let states = receipts
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderWebhookReceiptRecord>()
                    .order_by(AiProviderWebhookReceiptRecordOrderByInput {
                        id: Some(OrderDirection::Asc),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("receipts should query")
        .into_iter()
        .map(|receipt| receipt.state)
        .collect::<Vec<_>>();
    assert_eq!(states, ["pending_reconciliation", "matched_pending"]);
}
