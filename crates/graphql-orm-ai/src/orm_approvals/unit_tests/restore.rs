use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{OrmSchemaModule as _, TransactionMode};
use graphql_orm::prelude::{Database, SqliteBackend};
use time::Duration;

use crate::AiError;
use crate::persistence::{AiApprovalRecord, AiRunRecord, AiRuntimeRecoveryRecord};

use super::support::{approved_wait, fixture, fixture_on, request_wait, seed_running_tool};

/// Exports every AI-owned table through the portable ORM backup runtime.
async fn export_snapshot(
    database: &Database<SqliteBackend>,
) -> (
    graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot,
    std::collections::BTreeMap<String, Vec<graphql_orm::graphql::orm::BackupRow>>,
) {
    use graphql_orm::graphql::orm::GraphqlOrmBackupRuntime;
    let entities = crate::AiSchemaModule.entities().to_vec();
    let schema = database.schema_snapshot("ai-approval-test-v1", &entities);
    let mut descriptors = database.list_backup_entities(&entities);
    descriptors.sort_by_key(|descriptor| (descriptor.export_order, descriptor.table_name.clone()));
    let mut snapshot = database
        .begin_consistent_snapshot()
        .await
        .expect("backup snapshot should begin");
    let mut rows = std::collections::BTreeMap::new();
    for descriptor in &descriptors {
        let exported = database
            .export_table_rows(&mut snapshot, descriptor)
            .await
            .expect("backup rows should export");
        rows.insert(descriptor.table_name.clone(), exported);
    }
    drop(snapshot);
    (schema, rows)
}

/// Restores an exported snapshot into a fresh, migrated, empty target.
async fn restore_snapshot(
    schema: &graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot,
    rows: &std::collections::BTreeMap<String, Vec<graphql_orm::graphql::orm::BackupRow>>,
) -> Database<SqliteBackend> {
    use graphql_orm::graphql::orm::{GraphqlOrmBackupRuntime, RestoreContext};
    let (target, _) = crate::migrated_test_database::migrated_test_database().await;
    let entities = crate::AiSchemaModule.entities().to_vec();
    let current = target.schema_snapshot("ai-approval-test-v1", &entities);
    let mut restore_source = rows.clone();
    target
        .restore_backup_rows(
            schema,
            &current,
            &mut restore_source,
            &RestoreContext::empty_database(),
        )
        .await
        .expect("snapshot should restore into an empty target");
    target
}

#[tokio::test]
async fn restored_snapshot_cannot_reissue_a_consumed_approval() {
    let fingerprint = crate::runtime::ai_schema_module_fingerprint().expect("module fingerprint");
    let fixture = fixture().await;
    let recovery =
        crate::OrmAiRuntimeRecoveryService::new(fixture.database.clone(), fixture.clock.clone());
    let gate = crate::AiRuntimeStartGate::new(fingerprint.clone());
    let source_epoch = recovery
        .open_start_gate(&gate)
        .await
        .expect("the source store's live epoch opens its runtime");

    let (running, requested, binding, preview) = approved_wait(&fixture).await;

    // The snapshot is taken while the grant is approved but unconsumed.
    let (schema, rows) = export_snapshot(&fixture.database).await;

    let claim = fixture
        .run_service
        .claim_next_approved("approval-before-restore")
        .await
        .expect("approved wait should be claimable")
        .expect("approved wait should be handed off");
    assert_eq!(claim.lease().recovery_epoch_id(), Some(source_epoch));
    fixture
        .approval_service
        .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
        .await
        .expect("approval should be consumed once before the restore");

    let restored = fixture_on(
        restore_snapshot(&schema, &rows).await,
        true,
        Some(fixture.principal.clone()),
    )
    .await;
    let restored_recovery =
        crate::OrmAiRuntimeRecoveryService::new(restored.database.clone(), restored.clock.clone());
    let restored_gate = crate::AiRuntimeStartGate::new(fingerprint.clone());

    // The restored epoch row is not live, so the gate cannot open and no
    // worker may claim the restored grant or consume it.
    assert!(matches!(
        restored_recovery.open_start_gate(&restored_gate).await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(!restored_gate.is_ready());
    assert!(matches!(
        restored
            .run_service
            .claim_next_approved("approval-after-restore")
            .await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        restored.run_service.claim_next("run-after-restore").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(
        restored
            .approval_service
            .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
            .await
            .is_err()
    );

    // Closure expires the grant and closes the run under a new
    // generation. The restore-closure epoch is not live.
    let restored_run = AiRunRecord::find_by_id(&restored.database, &running.run_id().0)
        .await
        .expect("restored run lookup")
        .expect("restored run");
    assert_eq!(restored_run.state, "waiting_approval");
    let applied = restored_recovery
        .reconcile_restore(
            &crate::OrmAiRestoreFactCollector::new(restored.database.clone()),
            fingerprint.clone(),
            Some("restore-operator".to_owned()),
        )
        .await
        .expect("restore closure should apply");
    assert!(!applied.is_repeat());
    assert!(applied.plan().plan().fatal_issue_count() > 0);
    assert_eq!(applied.closure().approvals_expired(), 1);
    assert_eq!(applied.closure().runs_recovery_required(), 1);
    assert!(matches!(
        restored_recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));

    let approval = AiApprovalRecord::find_by_id(&restored.database, &requested.approval_id().0)
        .await
        .expect("restored approval lookup")
        .expect("restored approval");
    assert_eq!(approval.state, "expired");
    assert_eq!(approval.consumed_uses, 0);
    let closed_run = AiRunRecord::find_by_id(&restored.database, &running.run_id().0)
        .await
        .expect("closed run lookup")
        .expect("closed run");
    assert_eq!(closed_run.state, "recovery_required");
    assert_eq!(
        closed_run.lease_generation,
        restored_run.lease_generation + 1
    );
    assert!(closed_run.lease_owner.is_none() && closed_run.lease_expires_at.is_none());

    // After review, an operator acknowledgement reopens the restored
    // store. The expired grant and the closed run stay closed.
    let reopened_epoch = restored_recovery
        .acknowledge_reviewed_restore(
            applied.epoch_id(),
            "restore-operator",
            "reviewed restored approvals and closed runs",
        )
        .await
        .expect("the reviewed closure should be acknowledged");
    restored_gate
        .open(&reopened_epoch)
        .expect("the acknowledged epoch opens the restored runtime");
    assert!(
        restored
            .run_service
            .claim_next_approved("approval-after-acknowledgement")
            .await
            .expect("an approved-wait scan should succeed")
            .is_none()
    );
    assert!(
        restored
            .approval_service
            .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
            .await
            .is_err()
    );
    let still_closed = AiRunRecord::find_by_id(&restored.database, &running.run_id().0)
        .await
        .expect("closed run lookup")
        .expect("closed run");
    assert_eq!(still_closed.state, "recovery_required");

    // The source deployment keeps its live epoch across restarts.
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("the source epoch stays live")
            .epoch_id(),
        source_epoch
    );
}

/// A backup carries whether a run started a consequential call, so a restored
/// run gets the same retry decision as the original.
#[tokio::test]
async fn a_restored_run_keeps_the_record_of_its_consequential_calls() {
    let fixture = fixture().await;
    let (running, requested, binding, preview) = approved_wait(&fixture).await;
    let claim = fixture
        .run_service
        .claim_next_approved("approval-before-backup")
        .await
        .unwrap()
        .unwrap();
    fixture
        .approval_service
        .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
        .await
        .unwrap();
    let (untouched, _) = seed_running_tool(&fixture).await;
    let (schema, rows) = export_snapshot(&fixture.database).await;
    let restored = restore_snapshot(&schema, &rows).await;
    for (run_id, expected) in [
        (running.run_id(), 0),
        (untouched.run_id(), untouched.lease_generation()),
    ] {
        let run = AiRunRecord::find_by_id(&restored, &run_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.effect_free_generation, Some(expected));
    }
}

/// A backup carries whether a run stored its answer, so a restored run is
/// refused a retry as the original is (#1606).
#[tokio::test]
async fn a_restored_run_keeps_the_record_of_its_answer() {
    let fixture = fixture().await;
    let (answered, _) = seed_running_tool(&fixture).await;
    let (unanswered, _) = seed_running_tool(&fixture).await;
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "UPDATE graphql_orm_ai_runs SET assistant_output_generation = {} WHERE id = '{}'",
            answered.lease_generation(),
            answered.run_id().0
        ),
    )
    .await;
    let (schema, rows) = export_snapshot(&fixture.database).await;
    let restored = restore_snapshot(&schema, &rows).await;
    for (run_id, expected) in [
        (answered.run_id(), Some(answered.lease_generation())),
        (unanswered.run_id(), None),
    ] {
        let run = AiRunRecord::find_by_id(&restored, &run_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.assistant_output_generation, expected);
    }
}

#[tokio::test]
async fn consumption_refuses_when_the_store_epoch_is_no_longer_live() {
    let fixture = fixture().await;
    let (_, requested, binding, preview) = approved_wait(&fixture).await;
    let claim = fixture
        .run_service
        .claim_next_approved("approval-epoch-worker")
        .await
        .expect("approved wait should be claimable")
        .expect("approved wait should be handed off");

    // Close the store without touching the run, its lease, or the grant:
    // only the in-transaction epoch check can refuse consumption.
    crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
    assert!(matches!(
        fixture
            .approval_service
            .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
            .await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[tokio::test]
async fn an_empty_ledger_over_existing_approvals_stays_closed_until_acknowledged() {
    let fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
    let (running, _) = seed_running_tool(&fixture).await;

    // An empty ledger over existing state: a store upgraded to this
    // release, or restored from a backup taken before its first epoch.
    let epochs = AiRuntimeRecoveryRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .expect("ledger rows");
    for epoch in epochs {
        let id = epoch.id;
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.delete_by_id::<AiRuntimeRecoveryRecord>(&id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .expect("ledger row should delete");
    }
    assert!(matches!(
        fixture.run_service.heartbeat(&running).await,
        Err(AiError::RuntimeNotReady)
    ));
    let recovery =
        crate::OrmAiRuntimeRecoveryService::new(fixture.database.clone(), fixture.clock.clone());
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        fixture
            .run_service
            .claim_next_approved("pre-epoch-worker")
            .await,
        Err(AiError::RuntimeNotReady)
    ));

    let applied = recovery
        .reconcile_restore(
            &crate::OrmAiRestoreFactCollector::new(fixture.database.clone()),
            crate::runtime::ai_schema_module_fingerprint().expect("module fingerprint"),
            Some("restore-operator".to_owned()),
        )
        .await
        .expect("restore closure should apply");
    assert_eq!(applied.closure().approvals_expired(), 1);
    assert_eq!(applied.closure().runs_recovery_required(), 2);
    recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "restore-operator", "reviewed")
        .await
        .expect("the reviewed closure should be acknowledged");
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval lookup")
        .expect("approval");
    assert_eq!(approval.state, "expired");
    assert!(matches!(
        fixture.run_service.heartbeat(&running).await,
        Err(AiError::Conflict)
    ));
}
