use graphql_orm::graphql::orm::OrmSchemaModule;
use graphql_orm::prelude::{Database, SqliteBackend};
use uuid::Uuid;

use crate::persistence::{AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaiterRecord};
use crate::{AiRestoreAuditKind, AiRestoreAuditStatus};

use super::super::OrmAiRestoreFactCollector;
use super::fixtures::database;

async fn seed_waiter_and_adoption(
    database: &Database<SqliteBackend>,
    waiter_state: &str,
    adoption_state: &str,
) {
    let waiter_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    let tool_call_id = Uuid::new_v4();
    AiSubscriptionWaiterRecord::insert(
        database,
        crate::persistence::CreateAiSubscriptionWaiterRecordInput {
            id: waiter_id,
            run_id,
            session_id: Uuid::new_v4(),
            tool_call_id,
            source_attempt_id: Uuid::new_v4(),
            source_lease_generation: 1,
            source_checkpoint_id: Uuid::new_v4(),
            source_checkpoint_fingerprint: "source-checkpoint-fp".to_owned(),
            parked_checkpoint_id: Uuid::new_v4(),
            parked_checkpoint_fingerprint: "parked-checkpoint-fp".to_owned(),
            owner_principal_kind: "user".to_owned(),
            owner_subject: "restore-test".to_owned(),
            principal_reference: serde_json::json!({"subject": "restore-test"}),
            principal_reference_fingerprint: "principal-fp".to_owned(),
            scope_key: "workspace:restore".to_owned(),
            scope_kind: "workspace".to_owned(),
            scope_id: "restore".to_owned(),
            tenant_id: None,
            target_id: "local-application".to_owned(),
            source_id: "source-1".to_owned(),
            source_registration_fingerprint: "source-reg-fp".to_owned(),
            semantic_catalog_fingerprint: "semantic-fp".to_owned(),
            operation_fingerprint: "op-fp".to_owned(),
            target_schema_fingerprint: "schema-fp".to_owned(),
            capability_fingerprint: "cap-fp".to_owned(),
            plan_fingerprint: "plan-fp".to_owned(),
            compiled_descriptor_fingerprint: "desc-fp".to_owned(),
            operation_name: "RecordChanged".to_owned(),
            operation_document_hash: "doc-hash".to_owned(),
            result_projection_fingerprint: "proj-fp".to_owned(),
            disclosure_schema_fingerprint: "disc-fp".to_owned(),
            variables_fingerprint: "vars-fp".to_owned(),
            condition_fingerprint: "cond-fp".to_owned(),
            waiter_fingerprint: format!("waiter-fp-{waiter_id}"),
            protected_request: None,
            cursor_fingerprint: "cursor-fp".to_owned(),
            protected_cursor: None,
            events_examined: 1,
            maximum_events: 1,
            expires_at: 2_000_000_000,
            state: waiter_state.to_owned(),
            claim_owner: None,
            claim_generation: 1,
            claim_expires_at: None,
            claim_failure_kinds: 0,
        },
    )
    .await
    .expect("waiter should insert");

    AiSubscriptionWaitAdoptionRecord::insert(
        database,
        crate::persistence::CreateAiSubscriptionWaitAdoptionRecordInput {
            id: Uuid::new_v4(),
            waiter_id,
            run_id,
            tool_call_id,
            outcome_kind: "matched".to_owned(),
            source_event_fingerprint: Some("event-fp".to_owned()),
            cursor_fingerprint: "cursor-fp".to_owned(),
            outcome_fingerprint: "outcome-fp".to_owned(),
            checkpoint_fingerprint: "checkpoint-fp".to_owned(),
            protected_outcome: None,
            state: adoption_state.to_owned(),
            queued_at: 1_900_000_000,
            claimed_attempt_id: (adoption_state == "consumed").then(Uuid::new_v4),
            claimed_lease_generation: (adoption_state == "consumed").then_some(2),
            consumed_at: (adoption_state == "consumed").then_some(1_900_000_010),
        },
    )
    .await
    .expect("adoption should insert");
}

#[tokio::test]
async fn sqlite_failed_adoption_backup_advertises_0_89_0_and_older_0_86_0_backup_restores_with_reviewed_mismatch()
 {
    use graphql_orm::graphql::orm::{
        EntityMetadata, SchemaModuleCatalog, SchemaModuleDescriptor, SchemaModuleRestoreHook,
    };

    struct LegacyAiSchemaModule086;
    static LEGACY_DESCRIPTOR: SchemaModuleDescriptor = SchemaModuleDescriptor::new(
        crate::AI_SCHEMA_MODULE_ID,
        "0.86.0",
        crate::AI_TABLE_NAMESPACE,
    );
    impl OrmSchemaModule for LegacyAiSchemaModule086 {
        fn descriptor(&self) -> &SchemaModuleDescriptor {
            &LEGACY_DESCRIPTOR
        }
        fn entities(&self) -> &[&'static EntityMetadata] {
            crate::AiSchemaModule.entities()
        }
        fn restore_hooks(&self) -> &[SchemaModuleRestoreHook] {
            crate::AiSchemaModule.restore_hooks()
        }
    }

    let current_catalog =
        SchemaModuleCatalog::compose(&[&crate::AiSchemaModule]).expect("current module catalog");
    let legacy_catalog = SchemaModuleCatalog::compose(&[&LegacyAiSchemaModule086])
        .expect("legacy 0.86.0 module catalog");
    let current_module = &current_catalog.modules()[0];
    let legacy_module = &legacy_catalog.modules()[0];
    assert_eq!(current_module.version, "0.93.0");
    assert_eq!(current_module.version, crate::AI_SCHEMA_MODULE_VERSION);
    assert_ne!(current_module.fingerprint, legacy_module.fingerprint);

    // 1. A 0.89.0 store holding a `failed` adoption advertises 0.89.0,
    //    validates cleanly under 0.89.0 restore, and causes a 0.86.0
    //    reconciler to report a fatal module fingerprint mismatch.
    let new_db = database().await;
    seed_waiter_and_adoption(&new_db, "failed", "failed").await;
    let collector = OrmAiRestoreFactCollector::new(new_db.clone());
    let collected = collector
        .collect(current_module.fingerprint.clone())
        .await
        .expect("0.89.0 snapshot with failed adoption collects");
    assert_eq!(collected.facts().invalid_coordinator_checkpoint_count, 0);
    let current_plan = crate::AiRestoreReconciler::new(current_module.fingerprint.clone())
        .plan_collected(&collected)
        .expect("0.89.0 reconciler plans cleanly");
    assert!(
        !current_plan.plan().issues.iter().any(|issue| {
            matches!(
                issue.code.as_str(),
                "AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID"
                    | "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
            )
        }),
        "0.89.0 restore must accept failed adoption: {:?}",
        current_plan.plan().issues
    );
    let legacy_plan = crate::AiRestoreReconciler::new(legacy_module.fingerprint.clone())
        .plan_collected(&collected)
        .expect("0.86.0 reconciler plans mismatch");
    assert!(
        legacy_plan.plan().issues.iter().any(|issue| {
            issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
                && issue.severity == crate::AiRestoreIssueSeverity::Fatal
        }),
        "0.86.0 restore must report fatal fingerprint mismatch on 0.89.0 backup: {:?}",
        legacy_plan.plan().issues
    );

    let clock = std::sync::Arc::new(agql_auth::SystemClock);
    let recovery = crate::OrmAiRuntimeRecoveryService::new(new_db.clone(), clock.clone());
    let applied = recovery
        .reconcile_restore(&collector, current_module.fingerprint.clone(), None)
        .await
        .expect("0.89.0 restore reconciles cleanly");
    assert!(
        !applied.plan().plan().issues.iter().any(|issue| {
            matches!(
                issue.code.as_str(),
                "AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID"
                    | "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
            )
        }),
        "0.89.0 reconcile must accept failed adoption: {:?}",
        applied.plan().plan().issues
    );
    let live_proof = recovery
        .acknowledge_reviewed_restore(
            applied.epoch_id(),
            "restore-operator",
            "verified 0.89.0 backup with failed adoption",
        )
        .await
        .expect("operator acknowledgement opens live 0.89.0 epoch");
    let epoch_row =
        crate::persistence::AiRuntimeRecoveryRecord::find_by_id(&new_db, &live_proof.epoch_id())
            .await
            .expect("epoch lookup")
            .expect("live epoch row");
    assert_eq!(epoch_row.module_version, "0.93.0");
    assert_eq!(epoch_row.module_fingerprint, current_module.fingerprint);

    // 2. An older 0.86.0 backup (with 0.86.0 epoch row and all previously
    //    valid settled adoption states) needs no DDL for the adoption
    //    states to reach 0.89.0. The module also adds the two session
    //    triage tables, which this fixture already creates, so the plan is
    //    empty. Per the collector contract, reconcile_restore receives the
    //    authentic 0.86.0 module fingerprint from the verified backup
    //    manifest; the coordinator-checkpoint audit stays clean, the only
    //    non-incomplete fatal issue is the expected fingerprint mismatch,
    //    and operator acknowledgement then opens a live 0.89.0 epoch.
    let legacy_db = database().await;
    crate::persistence::AiRuntimeRecoveryRecord::insert(
        &legacy_db,
        crate::persistence::CreateAiRuntimeRecoveryRecordInput {
            id: Uuid::new_v4(),
            epoch_sequence: 1,
            module_version: "0.86.0".to_owned(),
            module_fingerprint: legacy_module.fingerprint.clone(),
            state: "live".to_owned(),
            start_gate_open: true,
            recorded_locally_at: None,
            fatal_issue_count: 0,
            warning_count: 0,
            action_counts: serde_json::json!({}),
            operator_subject: None,
            completed_at: Some(1_900_000_000),
        },
    )
    .await
    .expect("0.86.0 restored epoch inserts");
    seed_waiter_and_adoption(&legacy_db, "adopted", "consumed").await;
    seed_waiter_and_adoption(&legacy_db, "cancelled", "cancelled").await;
    seed_waiter_and_adoption(&legacy_db, "recovery_required", "recovery_required").await;

    let upgrade = legacy_db
        .schema()
        .plan_migration_to_entities(
            "ai-upgrade-0-89-0",
            "AI 0.86.0 to 0.89.0",
            crate::AiSchemaModule.entities(),
        )
        .await
        .expect("0.86.0 to 0.89.0 plan succeeds");
    assert!(
        upgrade.steps.is_empty(),
        "0.86.0 to 0.89.0 needs no physical DDL steps: {:?}",
        upgrade.statements
    );

    let legacy_collector = OrmAiRestoreFactCollector::new(legacy_db.clone());
    let unupgraded = legacy_collector
        .collect(legacy_module.fingerprint.clone())
        .await
        .expect("0.86.0 snapshot collects");
    assert_eq!(unupgraded.facts().invalid_coordinator_checkpoint_count, 0);
    assert!(
        !matches!(
            unupgraded
                .audit_statuses()
                .get(&AiRestoreAuditKind::CoordinatorCheckpoints),
            Some(AiRestoreAuditStatus::Invalid { .. })
        ),
        "0.86.0 adoption states must not trigger invalid coordinator checkpoints: {:?}",
        unupgraded
            .audit_statuses()
            .get(&AiRestoreAuditKind::CoordinatorCheckpoints)
    );

    let legacy_recovery = crate::OrmAiRuntimeRecoveryService::new(legacy_db.clone(), clock);
    // Pass the authentic 0.86.0 module fingerprint from the verified backup
    // manifest rather than substituting the destination 0.89.0 fingerprint.
    let restored = legacy_recovery
        .reconcile_restore(
            &legacy_collector,
            legacy_module.fingerprint.clone(),
            Some("restore-operator".to_owned()),
        )
        .await
        .expect("0.86.0 backup reconciles under 0.89.0 with authentic manifest fingerprint");
    let non_incomplete_fatal_codes = restored
        .plan()
        .plan()
        .issues
        .iter()
        .filter(|issue| {
            issue.severity == crate::AiRestoreIssueSeverity::Fatal
                && issue.code != "AI_RESTORE_AUDIT_INCOMPLETE"
        })
        .map(|issue| issue.code.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        non_incomplete_fatal_codes,
        vec!["AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"],
        "0.86.0 adoption states must stay valid and only the expected schema fingerprint mismatch may be fatal: {:?}",
        restored.plan().plan().issues
    );
    let reopened = legacy_recovery
        .acknowledge_reviewed_restore(
            restored.epoch_id(),
            "restore-operator",
            "reviewed expected 0.86.0->0.89.0 fingerprint mismatch after verifying zero DDL steps",
        )
        .await
        .expect("reviewed acknowledgement opens live 0.89.0 epoch");
    let reopened_row =
        crate::persistence::AiRuntimeRecoveryRecord::find_by_id(&legacy_db, &reopened.epoch_id())
            .await
            .expect("epoch lookup")
            .expect("reopened epoch");
    assert_eq!(reopened_row.module_version, "0.93.0");
    assert_eq!(reopened_row.module_fingerprint, current_module.fingerprint);
    assert_eq!(reopened_row.state, "live");
    assert!(reopened_row.start_gate_open);
    let proof = legacy_recovery
        .readiness_proof()
        .await
        .expect("reopened 0.89.0 store yields readiness proof");
    assert_eq!(proof.epoch_id(), reopened.epoch_id());
}
