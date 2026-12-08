use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{
    ApplyOptions, ColumnBackupPolicy, Entity, OrmSchemaModule, TransactionMode,
};
use graphql_orm::prelude::SqliteBackend;
use uuid::Uuid;

use super::fencing::gate_admits_lease;
use super::ledger::{EPOCH_STATE_LIVE, PreparedEpoch, current_epoch, epoch_is_live, insert_epoch};
use super::tests_support::{
    database, now, principal_reference, reconcile, run, seed_approval, seed_consent, seed_run,
    seed_session, services,
};
use crate::AiError;
use crate::persistence::{AiApprovalRecord, AiEgressConsentRecord, AiRuntimeRecoveryRecord};

/// The 0.127.0 shape of the run table, before `recovery_epoch_id`.
#[derive(
    graphql_orm::prelude::GraphQLEntity,
    graphql_orm::prelude::GraphQLOperations,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "graphql_orm_ai_runs",
    plural = "LegacyGraphqlOrmAiRuns",
    default_sort = "created_at ASC"
)]
struct LegacyAiRunRecord {
    pub execution_selection: Option<String>,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub input_message_id: graphql_orm::uuid::Uuid,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub principal_reference: serde_json::Value,
    #[filterable(type = "string")]
    pub state: String,
    pub attempt_id: Option<graphql_orm::uuid::Uuid>,
    pub lease_owner: Option<String>,
    pub lease_generation: i64,
    pub lease_expires_at: Option<i64>,
    pub lease_heartbeat_at: Option<i64>,
    pub retry_count: i64,
    pub next_attempt_at: Option<i64>,
    pub error_code: Option<String>,
    pub latest_checkpoint_id: Option<graphql_orm::uuid::Uuid>,
    pub cancellation_request_id: Option<graphql_orm::uuid::Uuid>,
    pub cancellation_requested_at: Option<i64>,
    #[sortable]
    pub created_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// The 0.127.0 shape of the recovery table, which that release never wrote.
#[derive(
    graphql_orm::prelude::GraphQLEntity,
    graphql_orm::prelude::GraphQLOperations,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "graphql_orm_ai_runtime_recovery",
    plural = "LegacyGraphqlOrmAiRuntimeRecovery",
    default_sort = "created_at DESC"
)]
struct LegacyAiRuntimeRecoveryRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    pub module_version: String,
    pub module_fingerprint: String,
    pub state: String,
    pub start_gate_open: bool,
    pub fatal_issue_count: i64,
    pub warning_count: i64,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub action_counts: serde_json::Value,
    pub operator_subject: Option<String>,
    #[sortable]
    pub created_at: i64,
    pub completed_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

#[tokio::test]
async fn a_prior_schema_store_with_runs_upgrades_and_opens() {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let mut prior_entities = module
        .entities()
        .iter()
        .copied()
        .filter(|entity| {
            !matches!(
                entity.table_name,
                "graphql_orm_ai_runs" | "graphql_orm_ai_runtime_recovery"
            )
        })
        .collect::<Vec<_>>();
    prior_entities.push(LegacyAiRunRecord::metadata());
    prior_entities.push(LegacyAiRuntimeRecoveryRecord::metadata());
    let prior_plan = database
        .schema()
        .plan_migration_to_entities("ai-recovery-prior-v1", "prior AI schema", &prior_entities)
        .await
        .expect("prior AI schema should plan");
    database
        .schema()
        .apply_migration(&prior_plan, ApplyOptions::default())
        .await
        .expect("prior AI schema should apply");
    let legacy_run = Uuid::new_v4();
    let legacy_reference = principal_reference();
    let legacy_session = seed_session(&database, &legacy_reference).await;
    LegacyAiRunRecord::insert(
        &database,
        CreateLegacyAiRunRecordInput {
            execution_selection: None,
            id: legacy_run,
            session_id: legacy_session,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(&legacy_reference)
                .expect("principal reference should serialize"),
            state: "queued".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
        },
    )
    .await
    .expect("a prior-schema run should insert");

    let current_plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-recovery-current-v1",
            "current AI schema",
            module.entities(),
        )
        .await
        .expect("current AI schema should plan");
    database
        .schema()
        .apply_migration(&current_plan, ApplyOptions::default())
        .await
        .expect("the recovery ledger and run epoch columns should migrate in place");
    let repeated = database
        .schema()
        .plan_migration_to_entities(
            "ai-recovery-current-v2",
            "current AI schema",
            module.entities(),
        )
        .await
        .expect("current AI schema should replan");
    assert!(repeated.steps.is_empty() && repeated.statements.is_empty());

    // The upgraded store already holds runs. The operator records that it
    // was upgraded in place, so its runs stay as they were.
    let (recovery, runs, gate) = services(&database);
    assert!(matches!(
        recovery.open_start_gate(&gate).await,
        Err(AiError::RuntimeNotReady)
    ));
    let proof = recovery
        .acknowledge_in_place_upgrade("upgrade-operator", "upgraded 0.127.0 in place")
        .await
        .expect("an in-place upgrade should open the store");
    gate.open(&proof).expect("the first epoch opens the gate");
    assert_eq!(run(&database, legacy_run).await.state, "queued");
    let lease = runs
        .claim_next("upgraded-worker")
        .await
        .expect("claim")
        .expect("the prior-schema run should lease");
    assert_eq!(lease.run_id().0, legacy_run);
    assert!(gate_admits_lease(&gate, &lease));
    let duplicate = database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                let current = current_epoch(tx).await?.expect("current epoch");
                insert_epoch(
                    tx,
                    PreparedEpoch {
                        id: Uuid::new_v4(),
                        sequence: current.epoch_sequence,
                        module_fingerprint: current.module_fingerprint,
                        state: EPOCH_STATE_LIVE,
                        fatal_issue_count: 0,
                        warning_count: 0,
                        action_counts: serde_json::json!({}),
                        operator_subject: None,
                        now: 1,
                    },
                )
                .await
            })
        })
        .await;
    assert!(duplicate.is_err(), "epoch sequences must stay unique");
}

#[test]
fn portable_backups_exclude_the_deployment_local_marker() {
    let entities = crate::AiSchemaModule.entities().to_vec();
    let descriptors = graphql_orm::graphql::orm::backup_descriptors_from_entities(&entities);
    let ledger = descriptors
        .iter()
        .find(|descriptor| descriptor.table_name == "graphql_orm_ai_runtime_recovery")
        .expect("ledger is part of the AI backup");
    let marker = ledger
        .columns
        .iter()
        .find(|column| column.column_name == "recorded_locally_at")
        .expect("deployment-local marker column");
    assert_eq!(marker.backup_policy, ColumnBackupPolicy::Exclude);
}

#[tokio::test]
async fn an_empty_ledger_refuses_claims_and_lease_recovery() {
    let database = database().await;
    let (recovery, runs, gate) = services(&database);
    assert!(matches!(
        runs.claim_next("recovery-worker").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        runs.claim_next_approved("recovery-worker").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        runs.recover_expired_leases().await,
        Err(AiError::RuntimeNotReady)
    ));
    recovery
        .open_start_gate(&gate)
        .await
        .expect("first epoch should open the gate");
    seed_run(&database, "queued").await;
    let lease = runs
        .claim_next("recovery-worker")
        .await
        .expect("claim")
        .expect("queued run should lease");
    assert_eq!(lease.recovery_epoch_id(), gate.epoch_id());
    assert!(gate_admits_lease(&gate, &lease));
}

#[tokio::test]
async fn in_place_upgrade_opens_an_existing_store_without_closing_its_work() {
    let database = database().await;
    let (recovery, runs, gate) = services(&database);
    let queued = seed_run(&database, "queued").await;
    let running = seed_run(&database, "running").await;
    let approval = seed_approval(&database).await;
    let consent = seed_consent(&database).await;
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        recovery
            .acknowledge_in_place_upgrade("upgrade-operator", "\u{7}")
            .await,
        Err(AiError::InvalidInput(_))
    ));

    let proof = recovery
        .acknowledge_in_place_upgrade("upgrade-operator", "upgraded 0.127.0 in place")
        .await
        .expect("an in-place upgrade should open the store");
    gate.open(&proof).expect("the first epoch opens the gate");

    // Runs, approvals and consents are untouched; only the lease granted
    // before epochs existed is fenced for ordinary recovery.
    let queued_row = run(&database, queued).await;
    assert_eq!(queued_row.state, "queued");
    assert_eq!(queued_row.lease_expires_at, None);
    let running_row = run(&database, running).await;
    assert_eq!(running_row.state, "running");
    assert_eq!(running_row.lease_expires_at, Some(now().unix_timestamp()));
    assert_eq!(
        AiApprovalRecord::find_by_id(&database, &approval)
            .await
            .expect("lookup")
            .expect("approval")
            .state,
        "approved"
    );
    assert_eq!(
        AiEgressConsentRecord::find_by_id(&database, &consent)
            .await
            .expect("lookup")
            .expect("consent")
            .revoked_at,
        None
    );
    let epoch = AiRuntimeRecoveryRecord::find_by_id(&database, &proof.epoch_id())
        .await
        .expect("lookup")
        .expect("first epoch");
    assert!(epoch_is_live(&epoch));
    assert_eq!(epoch.operator_subject.as_deref(), Some("upgrade-operator"));
    assert_eq!(epoch.action_counts["reason"], "upgraded 0.127.0 in place");
    assert_eq!(epoch.action_counts["leasesFenced"], 1);

    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("the acknowledged epoch is live")
            .epoch_id(),
        proof.epoch_id()
    );
    assert!(matches!(
        recovery
            .acknowledge_in_place_upgrade("upgrade-operator", "again")
            .await,
        Err(AiError::Conflict)
    ));
    let lease = runs
        .claim_next("upgraded-worker")
        .await
        .expect("claim")
        .expect("the queued run should lease");
    assert_eq!(lease.run_id().0, queued);
    assert!(gate_admits_lease(&gate, &lease));

    // The fenced pre-epoch lease recovers through the ordinary path.
    let report = runs
        .recover_expired_leases()
        .await
        .expect("fenced leases should recover through the ordinary path");
    assert_eq!(report.recovery_required, 1);
    let recovered = run(&database, running).await;
    assert_eq!(recovered.state, "recovery_required");
    assert!(recovered.lease_owner.is_none() && recovered.lease_expires_at.is_none());
}

#[tokio::test]
async fn in_place_upgrade_is_refused_once_the_ledger_has_any_row() {
    let fresh = database().await;
    let (recovery, _, _) = services(&fresh);
    recovery.readiness_proof().await.expect("a new store opens");
    assert!(matches!(
        recovery
            .acknowledge_in_place_upgrade("upgrade-operator", "upgraded in place")
            .await,
        Err(AiError::Conflict)
    ));

    let restored = database().await;
    let (recovery, _, _) = services(&restored);
    seed_run(&restored, "queued").await;
    reconcile(&recovery).await;
    assert!(matches!(
        recovery
            .acknowledge_in_place_upgrade("upgrade-operator", "upgraded in place")
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[tokio::test]
async fn module_upgrade_records_a_live_successor_without_repairs() {
    let database = database().await;
    let (recovery, _, _) = services(&database);
    let previous = Uuid::new_v4();
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                insert_epoch(
                    tx,
                    PreparedEpoch {
                        id: previous,
                        sequence: 1,
                        module_fingerprint: "previous-module".to_owned(),
                        state: EPOCH_STATE_LIVE,
                        fatal_issue_count: 0,
                        warning_count: 0,
                        action_counts: serde_json::json!({}),
                        operator_subject: None,
                        now: 1_800_000_000,
                    },
                )
                .await
            })
        })
        .await
        .expect("previous epoch should insert");
    let consent = seed_consent(&database).await;

    let proof = recovery
        .readiness_proof()
        .await
        .expect("upgrade should record a live successor");
    assert_ne!(proof.epoch_id(), previous);
    let current = AiRuntimeRecoveryRecord::find_by_id(&database, &proof.epoch_id())
        .await
        .expect("lookup")
        .expect("successor epoch");
    assert_eq!(current.epoch_sequence, 2);
    assert!(epoch_is_live(&current));
    let consent = AiEgressConsentRecord::find_by_id(&database, &consent)
        .await
        .expect("lookup")
        .expect("consent");
    assert_eq!(consent.revoked_at, None);
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("restart reopens the successor")
            .epoch_id(),
        proof.epoch_id()
    );
}
