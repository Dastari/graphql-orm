//! End-to-end host wiring test running `graphql-orm-ai`'s
//! `AiBackupRestorePreflight` inside `graphql-orm-backup`'s authenticated
//! `restore_snapshot_with_config` pipeline.

use std::collections::BTreeMap;
use std::error::Error;
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    ApplyOptions, GraphqlOrmBackupRuntime, OrmSchemaModule, SchemaModuleDescriptor,
    backup_descriptors_from_entities, stable_schema_module_fingerprint,
};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::{
    AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY, AI_SCHEMA_MODULE_ID, AI_SCHEMA_MODULE_VERSION,
    AI_TABLE_NAMESPACE, AiBackupRestorePreflight, AiBackupRestorePreflightDecision,
    AiBackupRestorePreflightError, AiBackupSchemaModuleIdentity, AiRestoreIssueSeverity,
    AiSchemaModule, OrmAiRestoreFactCollector, OrmAiRuntimeRecoveryService,
};
use graphql_orm_backup::{
    BackupError, BackupObjectIndex, BackupObjectRef, BackupRepository, BackupSnapshotConfig,
    FullBackupRequest, LocalBackupRepository, ManifestAuthenticator, ManifestKey, OrmBackupAdapter,
    RestoreContext, RestoreFailurePhase, RestoreMetadataValidator, RestoreSnapshotConfig,
    create_full_backup_with_config, load_manifest, restore_snapshot_with_config,
    snapshot_manifest_key, write_manifest,
};
use tempfile::TempDir;
use time::OffsetDateTime;
use uuid::Uuid;

struct EmptyObjectIndex;

#[async_trait]
impl BackupObjectIndex for EmptyObjectIndex {
    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn graphql_orm_backup::FullExportObjectCollector>, BackupError> {
        Ok(Box::new(
            graphql_orm_backup::StaticFullExportObjectCollector::empty(),
        ))
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn load_object(&self, _object: &BackupObjectRef) -> Result<bytes::Bytes, BackupError> {
        unreachable!("fixture backup contains no object blobs")
    }
}

/// Host-side bridge wiring `AiBackupRestorePreflight` into
/// `graphql-orm-backup`'s `RestoreMetadataValidator`.
struct AiModuleRestoreValidator {
    preflight: AiBackupRestorePreflight,
    last_decision: Mutex<Option<AiBackupRestorePreflightDecision>>,
}

impl AiModuleRestoreValidator {
    fn new(preflight: AiBackupRestorePreflight) -> Self {
        Self {
            preflight,
            last_decision: Mutex::new(None),
        }
    }

    fn take_decision(&self) -> Option<AiBackupRestorePreflightDecision> {
        self.last_decision.lock().expect("decision lock").take()
    }
}

impl RestoreMetadataValidator for AiModuleRestoreValidator {
    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError> {
        match self.preflight.check_metadata(metadata) {
            Ok(decision) => {
                *self.last_decision.lock().expect("decision lock") = Some(decision);
                Ok(())
            }
            Err(err) => Err(BackupError::restore_metadata_rejected_with_source(
                AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY,
                err.to_string(),
                err,
            )),
        }
    }
}

async fn migrated_sqlite() -> Database<SqliteBackend> {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("open in-memory SQLite");
    let module = AiSchemaModule;
    let plan = db
        .schema()
        .plan_migration_to_entities(
            "ai-backup-e2e-v1",
            "AI module e2e fixture",
            module.entities(),
        )
        .await
        .expect("plan AI migration");
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("apply AI migration");
    db
}

async fn total_ai_row_count(db: &Database<SqliteBackend>) -> usize {
    let entities = AiSchemaModule.entities().to_vec();
    let mut descriptors = db.list_backup_entities(&entities);
    descriptors.sort_by_key(|d| (d.export_order, d.table_name.clone()));
    let mut snapshot = db
        .begin_consistent_snapshot()
        .await
        .expect("begin snapshot");
    let mut total = 0_usize;
    for descriptor in &descriptors {
        let rows = db
            .export_table_rows(&mut snapshot, descriptor)
            .await
            .expect("export table rows");
        total += rows.len();
    }
    total
}

fn simulated_module_identity(version: &'static str) -> AiBackupSchemaModuleIdentity {
    let module = AiSchemaModule;
    let descriptor = SchemaModuleDescriptor::new(AI_SCHEMA_MODULE_ID, version, AI_TABLE_NAMESPACE);
    let fingerprint = stable_schema_module_fingerprint(
        &descriptor,
        &backup_descriptors_from_entities(module.entities()),
        module.restore_hooks(),
    );
    AiBackupSchemaModuleIdentity::new(AI_SCHEMA_MODULE_ID, version, fingerprint)
        .expect("valid simulated identity")
}

fn test_authenticator() -> ManifestAuthenticator {
    ManifestAuthenticator::new(ManifestKey::from_bytes(&[9; 32]).expect("test manifest key"))
        .with_repository_identity(Uuid::from_u128(0xA1_1097))
}

fn full_backup_request(snapshot_id: Uuid, created_at: i64) -> FullBackupRequest {
    FullBackupRequest {
        snapshot_id,
        app_id: "ai-backup-preflight-fixture".to_owned(),
        app_version: "1.0.0".to_owned(),
        created_at,
    }
}

fn orm_adapter(db: &Database<SqliteBackend>) -> OrmBackupAdapter {
    OrmBackupAdapter::new(Arc::new(db.clone()), AiSchemaModule.entities().to_vec())
        .with_migration_version("ai-backup-e2e-v1")
}

#[tokio::test]
async fn real_ai_preflight_inside_graphql_orm_backup_restore_enforces_all_identity_paths() {
    let now = OffsetDateTime::from_unix_timestamp(1_900_000_000).expect("timestamp");
    let clock = Arc::new(FixedClock::new(now));

    // Seed a source database with a live runtime-recovery epoch row using only
    // public graphql-orm-ai APIs.
    let source_db = migrated_sqlite().await;
    OrmAiRuntimeRecoveryService::new(source_db.clone(), clock.clone())
        .readiness_proof()
        .await
        .expect("seed initial live epoch");
    assert!(
        total_ai_row_count(&source_db).await > 0,
        "seeded source database must contain AI rows"
    );

    let temp = TempDir::new().expect("temp backup repository");
    let repository =
        LocalBackupRepository::new(temp.path()).with_manifest_authenticator(test_authenticator());

    // Take a sealed full backup recording the running AI schema module identity.
    let (identity_key, identity_value) =
        AiBackupSchemaModuleIdentity::current_metadata_entry().expect("current AI identity entry");
    let source_adapter =
        orm_adapter(&source_db).with_backup_metadata_entry(identity_key, identity_value.clone());
    let current_snapshot_id = Uuid::new_v4();
    let current_backup = create_full_backup_with_config(
        &repository,
        &source_adapter,
        &EmptyObjectIndex,
        full_backup_request(current_snapshot_id, now.unix_timestamp()),
        &BackupSnapshotConfig::new(),
    )
    .await
    .expect("create sealed full backup with AI module identity");
    assert_eq!(
        current_backup
            .manifest
            .metadata
            .get(AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY)
            .map(String::as_str),
        Some(identity_value.as_str())
    );

    // 1. Newer-module backup: an older running build refuses in Validation phase
    //    before any row import, preserving the typed NewerSchemaModule source
    //    and leaving every AI table untouched.
    let older_running = simulated_module_identity("0.84.0");
    let older_validator: Arc<dyn RestoreMetadataValidator> =
        Arc::new(AiModuleRestoreValidator::new(
            AiBackupRestorePreflight::for_module(older_running).expect("older preflight"),
        ));
    let newer_target = migrated_sqlite().await;
    let newer_adapter = orm_adapter(&newer_target);
    let err = restore_snapshot_with_config(
        &repository,
        &newer_adapter,
        current_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(older_validator),
    )
    .await
    .expect_err("older build must refuse newer-module backup before import");
    match err {
        BackupError::RestoreStageFailed { progress, source } => {
            assert_eq!(progress.phase, RestoreFailurePhase::Validation);
            assert!(!progress.target_may_have_changed());
            assert!(source.is_restore_metadata_rejected());
            let typed = source
                .source()
                .and_then(|inner| inner.downcast_ref::<AiBackupRestorePreflightError>())
                .expect("typed AiBackupRestorePreflightError source");
            assert!(matches!(
                typed,
                AiBackupRestorePreflightError::NewerSchemaModule {
                    backup_version,
                    running_version,
                    ..
                } if backup_version == AI_SCHEMA_MODULE_VERSION && running_version == "0.84.0"
            ));
        }
        other => panic!("expected RestoreStageFailed(Validation), got {other:?}"),
    }
    assert_eq!(
        total_ai_row_count(&newer_target).await,
        0,
        "refused newer-module restore must import zero rows"
    );

    // 2. Same-version backup restores normally through restore_snapshot_with_config
    //    and reconciles cleanly without fingerprint mismatch.
    let current_preflight =
        AiBackupRestorePreflight::for_current_module().expect("current preflight");
    let exact_validator = Arc::new(AiModuleRestoreValidator::new(current_preflight.clone()));
    let exact_target = migrated_sqlite().await;
    let exact_adapter = orm_adapter(&exact_target);
    restore_snapshot_with_config(
        &repository,
        &exact_adapter,
        current_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(
            Arc::clone(&exact_validator) as Arc<dyn RestoreMetadataValidator>
        ),
    )
    .await
    .expect("same-version backup restores cleanly");
    let exact_decision = exact_validator.take_decision().expect("recorded decision");
    assert!(matches!(
        exact_decision,
        AiBackupRestorePreflightDecision::ExactMatch { .. }
    ));
    assert!(total_ai_row_count(&exact_target).await > 0);
    let exact_recovery = OrmAiRuntimeRecoveryService::new(exact_target.clone(), clock.clone());
    let exact_applied = exact_recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(exact_target.clone()),
            exact_decision
                .snapshot_module_fingerprint()
                .expect("backup fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile same-version restore");
    assert!(
        !exact_applied
            .plan()
            .plan()
            .issues
            .iter()
            .any(|issue| issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH")
    );
    exact_recovery
        .acknowledge_reviewed_restore(
            exact_applied.epoch_id(),
            "operator",
            "reviewed same-version restore",
        )
        .await
        .expect("acknowledge same-version restore");

    // 3. Older-module backup is admitted by the validator and routes through
    //    reconcile_restore (fatal fingerprint mismatch) + acknowledge_reviewed_restore.
    let older_backup_id = simulated_module_identity("0.84.0");
    let (older_key, older_val) = older_backup_id
        .metadata_entry()
        .expect("older backup entry");
    let older_snapshot_id = Uuid::new_v4();
    let plain_source_adapter = orm_adapter(&source_db);
    create_full_backup_with_config(
        &repository,
        &plain_source_adapter,
        &EmptyObjectIndex,
        full_backup_request(older_snapshot_id, now.unix_timestamp() + 1),
        &BackupSnapshotConfig::new().with_metadata_entry(older_key, older_val),
    )
    .await
    .expect("create simulated older-module sealed backup");

    let older_path_validator = Arc::new(AiModuleRestoreValidator::new(current_preflight.clone()));
    let older_target = migrated_sqlite().await;
    let older_adapter = orm_adapter(&older_target);
    restore_snapshot_with_config(
        &repository,
        &older_adapter,
        older_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(
            Arc::clone(&older_path_validator) as Arc<dyn RestoreMetadataValidator>
        ),
    )
    .await
    .expect("older-module backup admitted for reviewed reconciliation");
    let older_decision = older_path_validator
        .take_decision()
        .expect("older decision");
    assert!(matches!(
        older_decision,
        AiBackupRestorePreflightDecision::OlderModule { .. }
    ));
    let older_recovery = OrmAiRuntimeRecoveryService::new(older_target.clone(), clock.clone());
    let older_applied = older_recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(older_target.clone()),
            older_decision
                .snapshot_module_fingerprint()
                .expect("older backup fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile older-module restore");
    assert!(older_applied.plan().plan().issues.iter().any(|issue| {
        issue.severity == AiRestoreIssueSeverity::Fatal
            && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
    }));
    let older_proof = older_recovery
        .acknowledge_reviewed_restore(
            older_applied.epoch_id(),
            "operator",
            "reviewed older-module restore",
        )
        .await
        .expect("acknowledge older-module restore");
    let verified_proof = older_recovery
        .readiness_proof()
        .await
        .expect("runtime readiness proof after reviewed older restore");
    assert_eq!(older_proof.epoch_id(), verified_proof.epoch_id());

    // 4. Same-version fingerprint mismatch routes through the reviewed-mismatch path.
    let divergent_id = AiBackupSchemaModuleIdentity::new(
        AI_SCHEMA_MODULE_ID,
        AI_SCHEMA_MODULE_VERSION,
        "0000000000000000",
    )
    .expect("divergent same-version identity");
    let (div_key, div_val) = divergent_id.metadata_entry().expect("divergent entry");
    let divergent_snapshot_id = Uuid::new_v4();
    create_full_backup_with_config(
        &repository,
        &plain_source_adapter,
        &EmptyObjectIndex,
        full_backup_request(divergent_snapshot_id, now.unix_timestamp() + 2),
        &BackupSnapshotConfig::new().with_metadata_entry(div_key, div_val),
    )
    .await
    .expect("create same-version fingerprint-mismatch sealed backup");

    let div_validator = Arc::new(AiModuleRestoreValidator::new(current_preflight.clone()));
    let div_target = migrated_sqlite().await;
    let div_adapter = orm_adapter(&div_target);
    restore_snapshot_with_config(
        &repository,
        &div_adapter,
        divergent_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(
            Arc::clone(&div_validator) as Arc<dyn RestoreMetadataValidator>
        ),
    )
    .await
    .expect("same-version fingerprint mismatch admitted for reviewed reconciliation");
    let div_decision = div_validator.take_decision().expect("divergent decision");
    assert!(matches!(
        div_decision,
        AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch { .. }
    ));
    let div_recovery = OrmAiRuntimeRecoveryService::new(div_target.clone(), clock.clone());
    let div_applied = div_recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(div_target.clone()),
            div_decision
                .snapshot_module_fingerprint()
                .expect("divergent backup fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile same-version mismatch restore");
    assert!(div_applied.plan().plan().issues.iter().any(|issue| {
        issue.severity == AiRestoreIssueSeverity::Fatal
            && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
    }));
    div_recovery
        .acknowledge_reviewed_restore(
            div_applied.epoch_id(),
            "operator",
            "reviewed same-version fingerprint mismatch",
        )
        .await
        .expect("acknowledge same-version mismatch restore");

    // 5. Legacy pre-identity backup (no AI identity metadata):
    //    - strict require_identity(true) refuses in Validation with zero rows written
    //    - default preflight admits and restores via existing path
    let legacy_snapshot_id = Uuid::new_v4();
    create_full_backup_with_config(
        &repository,
        &plain_source_adapter,
        &EmptyObjectIndex,
        full_backup_request(legacy_snapshot_id, now.unix_timestamp() + 3),
        &BackupSnapshotConfig::new(),
    )
    .await
    .expect("create legacy full backup without AI identity");

    let strict_validator: Arc<dyn RestoreMetadataValidator> = Arc::new(
        AiModuleRestoreValidator::new(current_preflight.clone().require_identity(true)),
    );
    let strict_target = migrated_sqlite().await;
    let strict_adapter = orm_adapter(&strict_target);
    let err = restore_snapshot_with_config(
        &repository,
        &strict_adapter,
        legacy_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(strict_validator),
    )
    .await
    .expect_err("strict preflight must refuse legacy backup without identity");
    match err {
        BackupError::RestoreStageFailed { progress, source } => {
            assert_eq!(progress.phase, RestoreFailurePhase::Validation);
            assert!(!progress.target_may_have_changed());
            let typed = source
                .source()
                .and_then(|inner| inner.downcast_ref::<AiBackupRestorePreflightError>())
                .expect("typed MissingModuleIdentity source");
            assert!(matches!(
                typed,
                AiBackupRestorePreflightError::MissingModuleIdentity { .. }
            ));
        }
        other => panic!("expected RestoreStageFailed(Validation), got {other:?}"),
    }
    assert_eq!(
        total_ai_row_count(&strict_target).await,
        0,
        "strict preflight refusal must import zero rows"
    );

    let legacy_validator = Arc::new(AiModuleRestoreValidator::new(current_preflight.clone()));
    let legacy_target = migrated_sqlite().await;
    let legacy_adapter = orm_adapter(&legacy_target);
    restore_snapshot_with_config(
        &repository,
        &legacy_adapter,
        legacy_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(
            Arc::clone(&legacy_validator) as Arc<dyn RestoreMetadataValidator>
        ),
    )
    .await
    .expect("default preflight admits legacy pre-identity backup");
    assert_eq!(
        legacy_validator.take_decision(),
        Some(AiBackupRestorePreflightDecision::LegacyWithoutIdentity)
    );
    assert!(total_ai_row_count(&legacy_target).await > 0);

    // 6. Sealed manifest carrying malformed AI identity JSON is refused before
    //    import with typed MalformedModuleIdentity and zero rows written.
    let malformed_snapshot_id = Uuid::new_v4();
    create_full_backup_with_config(
        &repository,
        &plain_source_adapter,
        &EmptyObjectIndex,
        full_backup_request(malformed_snapshot_id, now.unix_timestamp() + 4),
        &BackupSnapshotConfig::new()
            .with_metadata_entry(AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY, "{not-json"),
    )
    .await
    .expect("create sealed backup carrying malformed opaque metadata value");
    let mut loaded = load_manifest(&repository, malformed_snapshot_id)
        .await
        .expect("load malformed metadata manifest");
    repository
        .delete_blob(&snapshot_manifest_key(malformed_snapshot_id))
        .await
        .expect("remove prior manifest blob");
    write_manifest(&repository, &mut loaded)
        .await
        .expect("re-seal manifest");

    let malformed_validator: Arc<dyn RestoreMetadataValidator> =
        Arc::new(AiModuleRestoreValidator::new(current_preflight));
    let malformed_target = migrated_sqlite().await;
    let malformed_adapter = orm_adapter(&malformed_target);
    let err = restore_snapshot_with_config(
        &repository,
        &malformed_adapter,
        malformed_snapshot_id,
        RestoreContext::empty_database(),
        &RestoreSnapshotConfig::new().with_metadata_validator(malformed_validator),
    )
    .await
    .expect_err("malformed AI identity must be refused before import");
    match err {
        BackupError::RestoreStageFailed { progress, source } => {
            assert_eq!(progress.phase, RestoreFailurePhase::Validation);
            assert!(!progress.target_may_have_changed());
            let typed = source
                .source()
                .and_then(|inner| inner.downcast_ref::<AiBackupRestorePreflightError>())
                .expect("typed MalformedModuleIdentity source");
            assert!(matches!(
                typed,
                AiBackupRestorePreflightError::MalformedModuleIdentity { .. }
            ));
        }
        other => panic!("expected RestoreStageFailed(Validation), got {other:?}"),
    }
    assert_eq!(
        total_ai_row_count(&malformed_target).await,
        0,
        "malformed identity refusal must import zero rows"
    );
}
