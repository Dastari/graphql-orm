//! Incremental backup, staged restore, and synthetic-full compaction.

// `LocalBackupRepository::new` does not exist on Windows; see
// `new_trusted_windows_root`.
#![cfg(not(windows))]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use graphql_orm_backup::{
    BackupChangeAction, BackupChangeExport, BackupCompression, BackupError, BackupKind,
    BackupObjectIndex, BackupObjectRef, BackupRepository, BackupRow, BackupTableExport,
    CompactChainRequest, FullBackupRequest, GraphqlOrmBackupAdapter, GraphqlOrmBackupSchema,
    IncrementalBackupRequest, LocalBackupRepository, RestoreContext, RestoreFailurePhase,
    bytes_sha256_hex, compact_chain, create_full_backup, create_incremental_backup,
    database_changes_key, load_manifest, restore_snapshot, write_manifest,
};
use serde_json::{Map, Value};
use tempfile::TempDir;
use uuid::Uuid;

#[tokio::test]
async fn create_incremental_backup_writes_change_files_and_tombstones() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let changes = sample_changes();
    let database = MockDatabase::with_incremental(changes.clone());
    let objects = MockObjectIndex;
    // Incremental backups validate their parent chain before writing.
    create_full_backup(&repository, &database, &objects, full_request())
        .await
        .expect("parent full backup");

    let result = create_incremental_backup(
        &repository,
        &database,
        &objects,
        incremental_request(full_id()),
    )
    .await
    .expect("create incremental backup");

    assert_eq!(result.manifest.backup_kind, BackupKind::Incremental);
    assert_eq!(result.manifest.parent_snapshot_id, Some(full_id()));
    assert_eq!(result.manifest.database.changes.len(), 1);
    assert_eq!(result.manifest.database.row_count, changes.len() as u64);
    assert_eq!(result.manifest.tombstones.len(), 1);
    assert_eq!(
        result.manifest.tombstones[0].primary_key.as_deref(),
        Some("3")
    );
    assert!(
        repository
            .blob_exists(&database_changes_key(incremental_id(), "users"))
            .await
            .expect("change file exists")
    );
    assert_eq!(database.incremental_export_calls(), 1);
}

#[tokio::test]
async fn restore_snapshot_applies_incremental_chain_after_full_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let objects = MockObjectIndex;
    let source = MockDatabase::with_full(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: vec![backup_row("users", "1", "Ada")],
    }]);
    create_full_backup(&repository, &source, &objects, full_request())
        .await
        .expect("create full backup");

    let incremental_source = MockDatabase::with_incremental(sample_changes());
    create_incremental_backup(
        &repository,
        &incremental_source,
        &objects,
        incremental_request(full_id()),
    )
    .await
    .expect("create incremental backup");

    let target = MockDatabase::empty_restore_target();
    let result = restore_snapshot(
        &repository,
        &target,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect("restore chain");

    assert_eq!(result.manifest_chain_len, 2);
    assert_eq!(result.incremental_change_count, 3);
    assert_eq!(
        target.restored_full()[0].rows[0],
        backup_row("users", "1", "Ada")
    );
    assert_eq!(target.restored_incremental(), sample_changes());
}

#[tokio::test]
async fn compact_chain_writes_synthetic_full_snapshot() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let objects = MockObjectIndex;
    let source = MockDatabase::with_full(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: vec![
            backup_row("users", "1", "Ada"),
            backup_row("users", "3", "Delete Me"),
        ],
    }]);
    create_full_backup(&repository, &source, &objects, full_request())
        .await
        .expect("create full backup");

    let incremental_source = MockDatabase::with_incremental(sample_changes());
    create_incremental_backup(
        &repository,
        &incremental_source,
        &objects,
        incremental_request(full_id()),
    )
    .await
    .expect("create incremental backup");

    let result = compact_chain(
        &repository,
        CompactChainRequest {
            snapshot_id: compacted_id(),
            source_snapshot_id: incremental_id(),
            created_at: 1_775_174_402,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect("compact chain");

    assert_eq!(result.manifest.backup_kind, BackupKind::SyntheticFull);
    assert_eq!(result.manifest.parent_snapshot_id, None);
    assert_eq!(result.manifest.database.row_count, 2);

    let loaded = load_manifest(&repository, compacted_id())
        .await
        .expect("load compacted manifest");
    assert_eq!(loaded.backup_kind, BackupKind::SyntheticFull);

    let target = MockDatabase::empty_restore_target();
    restore_snapshot(
        &repository,
        &target,
        compacted_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect("restore compacted snapshot");

    let rows = &target.restored_full()[0].rows;
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&backup_row("users", "1", "Grace")));
    assert!(rows.contains(&backup_row("users", "2", "New")));
}

#[tokio::test]
async fn compact_chain_refuses_changes_to_composite_key_tables() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let objects = MockObjectIndex;
    let source = MockDatabase::with_full(vec![BackupTableExport {
        table_name: "memberships".to_string(),
        rows: vec![backup_row("memberships", r#"["a","1"]"#, "owner")],
    }]);
    create_full_backup(&repository, &source, &objects, full_request())
        .await
        .expect("create full backup");
    let incremental_source = MockDatabase::with_incremental(vec![BackupChangeExport {
        table_name: "memberships".to_string(),
        primary_key: r#"["a","2"]"#.to_string(),
        action: BackupChangeAction::Create,
        row: Some(backup_row("memberships", r#"["a","2"]"#, "member")),
        changed_at: 1_775_174_401,
    }]);
    create_incremental_backup(
        &repository,
        &incremental_source,
        &objects,
        incremental_request(full_id()),
    )
    .await
    .expect("create incremental backup");

    let error = compact_chain(
        &repository,
        CompactChainRequest {
            snapshot_id: compacted_id(),
            source_snapshot_id: incremental_id(),
            created_at: 1_775_174_402,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect_err("composite-key changes cannot be compacted");
    assert!(
        matches!(&error, BackupError::InvalidManifestChain { reason } if reason.contains("memberships")),
        "{error:?}"
    );
    assert!(
        load_manifest(&repository, compacted_id()).await.is_err(),
        "no compacted manifest is written"
    );
}

#[cfg(not(feature = "canonical-journal-keys"))]
#[tokio::test]
async fn compaction_refuses_canonical_payloads_without_exact_float_decoding() {
    let temp = TempDir::new().unwrap();
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let mut manifest = create_full_backup(
        &repository,
        &MockDatabase::with_full(vec![]),
        &MockObjectIndex,
        full_request(),
    )
    .await
    .unwrap()
    .manifest;
    repository
        .delete_blob(&graphql_orm_backup::snapshot_manifest_key(
            manifest.snapshot_id,
        ))
        .await
        .unwrap();
    manifest.graphql_orm_schema_hash = concat!("pg-canonical-keys-v1:", "fixture").into();
    write_manifest(&repository, &mut manifest).await.unwrap();

    let error = compact_chain(
        &repository,
        CompactChainRequest {
            snapshot_id: compacted_id(),
            source_snapshot_id: full_id(),
            created_at: 1_775_174_402,
            app_id: "example-app".into(),
            app_version: "0.1.0".into(),
        },
    )
    .await
    .expect_err("compaction must refuse the canonical chain without exact float decoding");
    assert!(
        matches!(error, BackupError::UnsupportedOperation { operation }
        if operation.contains("canonical-journal-keys"))
    );
    assert!(load_manifest(&repository, compacted_id()).await.is_err());
}

fn full_request() -> FullBackupRequest {
    FullBackupRequest {
        snapshot_id: full_id(),
        created_at: 1_775_174_400,
        app_id: "example-app".to_string(),
        app_version: "0.1.0".to_string(),
    }
}

fn incremental_request(parent_snapshot_id: Uuid) -> IncrementalBackupRequest {
    IncrementalBackupRequest {
        snapshot_id: incremental_id(),
        parent_snapshot_id,
        created_at: 1_775_174_401,
        app_id: "example-app".to_string(),
        app_version: "0.1.0".to_string(),
    }
}

fn sample_changes() -> Vec<BackupChangeExport> {
    vec![
        BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "1".to_string(),
            action: BackupChangeAction::Update,
            row: Some(backup_row("users", "1", "Grace")),
            changed_at: 1_775_174_401,
        },
        BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "2".to_string(),
            action: BackupChangeAction::Create,
            row: Some(backup_row("users", "2", "New")),
            changed_at: 1_775_174_401,
        },
        BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "3".to_string(),
            action: BackupChangeAction::Delete,
            row: None,
            changed_at: 1_775_174_401,
        },
    ]
}

fn backup_row(table_name: &str, primary_key: &str, name: &str) -> BackupRow {
    let mut values = Map::new();
    values.insert("name".to_string(), Value::String(name.to_string()));

    BackupRow {
        table_name: table_name.to_string(),
        primary_key: primary_key.to_string(),
        row_hash: bytes_sha256_hex(name.as_bytes()),
        values,
    }
}

fn full_id() -> Uuid {
    Uuid::parse_str("aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").expect("valid uuid")
}

fn incremental_id() -> Uuid {
    Uuid::parse_str("bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb").expect("valid uuid")
}

fn compacted_id() -> Uuid {
    Uuid::parse_str("cccccccc-cccc-4ccc-cccc-cccccccccccc").expect("valid uuid")
}

struct MockObjectIndex;

#[tokio::test]
async fn incremental_index_without_export_derivation_fails_closed() {
    struct LiveOnly;
    #[async_trait]
    impl BackupObjectIndex for LiveOnly {
        async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(vec![])
        }
        async fn list_objects_for_incremental_backup(
            &self,
            _: Uuid,
        ) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(vec![])
        }
        async fn load_object(&self, _: &BackupObjectRef) -> Result<bytes::Bytes, BackupError> {
            unreachable!()
        }
    }
    let dir = TempDir::new().unwrap();
    let repo = LocalBackupRepository::new(dir.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let db = MockDatabase::with_incremental(sample_changes());
    create_full_backup(&repo, &db, &MockObjectIndex, full_request())
        .await
        .unwrap();
    let error = create_incremental_backup(&repo, &db, &LiveOnly, incremental_request(full_id()))
        .await
        .expect_err("incremental index must derive references from exported changes");
    assert!(matches!(error, BackupError::UnsupportedOperation { .. }));
}

#[async_trait]
impl BackupObjectIndex for MockObjectIndex {
    async fn objects_from_incremental_export(
        &self,
        parent_snapshot_id: Uuid,
        _changes: &[graphql_orm_backup::BackupChangeExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        self.list_objects_for_incremental_backup(parent_snapshot_id)
            .await
    }

    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn graphql_orm_backup::FullExportObjectCollector>, BackupError> {
        Ok(Box::new(
            graphql_orm_backup::StaticFullExportObjectCollector::new(
                self.list_objects_for_full_backup().await?,
            ),
        ))
    }

    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn load_object(&self, _object: &BackupObjectRef) -> Result<bytes::Bytes, BackupError> {
        Err(BackupError::MissingBlob {
            key: "mock object".to_string(),
        })
    }
}

#[derive(Clone)]
struct MockDatabase {
    full_tables: Vec<BackupTableExport>,
    incremental_changes: Vec<BackupChangeExport>,
    incremental_export_calls: Arc<Mutex<u64>>,
    restored_full: Arc<Mutex<Vec<BackupTableExport>>>,
    restored_incremental: Arc<Mutex<Vec<BackupChangeExport>>>,
    fail_incremental_after_one: bool,
}

impl MockDatabase {
    fn with_full(full_tables: Vec<BackupTableExport>) -> Self {
        Self {
            full_tables,
            incremental_changes: Vec::new(),
            incremental_export_calls: Arc::default(),
            restored_full: Arc::default(),
            restored_incremental: Arc::default(),
            fail_incremental_after_one: false,
        }
    }

    fn with_incremental(incremental_changes: Vec<BackupChangeExport>) -> Self {
        Self {
            full_tables: Vec::new(),
            incremental_changes,
            incremental_export_calls: Arc::default(),
            restored_full: Arc::default(),
            restored_incremental: Arc::default(),
            fail_incremental_after_one: false,
        }
    }

    fn empty_restore_target() -> Self {
        Self::with_full(Vec::new())
    }

    fn incremental_export_calls(&self) -> u64 {
        *self
            .incremental_export_calls
            .lock()
            .expect("incremental calls lock")
    }

    fn restored_full(&self) -> Vec<BackupTableExport> {
        self.restored_full
            .lock()
            .expect("restored full lock")
            .clone()
    }

    fn restored_incremental(&self) -> Vec<BackupChangeExport> {
        self.restored_incremental
            .lock()
            .expect("restored incremental lock")
            .clone()
    }
}

#[async_trait]
impl GraphqlOrmBackupAdapter for MockDatabase {
    fn backup_metadata(&self) -> Result<std::collections::BTreeMap<String, String>, BackupError> {
        Ok(std::collections::BTreeMap::new())
    }

    fn validate_restore_metadata(
        &self,
        _metadata: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), BackupError> {
        Ok(())
    }

    async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
        Ok(GraphqlOrmBackupSchema {
            backend: "sqlite".to_string(),
            migration_version: "20260514000000".to_string(),
            schema_hash: "schema-hash".to_string(),
        })
    }

    async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
        Ok(self.restored_full().is_empty() && self.restored_incremental().is_empty())
    }

    async fn export_full(
        &self,
        sink: &mut dyn graphql_orm_backup::BackupTableExportSink,
    ) -> Result<(), BackupError> {
        for table in &self.full_tables {
            sink.write_table(table.clone()).await?;
        }
        Ok(())
    }

    async fn export_incremental(
        &self,
        _parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupChangeExport>, BackupError> {
        *self
            .incremental_export_calls
            .lock()
            .expect("incremental calls lock") += 1;
        Ok(self.incremental_changes.clone())
    }

    async fn restore_full(
        &self,
        _backup_schema: GraphqlOrmBackupSchema,
        source: &mut dyn graphql_orm_backup::BackupTableExportSource,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        let mut tables = Vec::new();
        for name in source.table_names() {
            if let Some(table) = source.take_table(&name).await? {
                tables.push(table);
            }
        }
        self.restored_full
            .lock()
            .expect("restored full lock")
            .extend(tables);
        Ok(())
    }

    async fn restore_incremental(
        &self,
        changes: Vec<BackupChangeExport>,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        if self.fail_incremental_after_one {
            self.restored_incremental
                .lock()
                .expect("restored incremental lock")
                .extend(changes.into_iter().take(1));
            return Err(BackupError::Database {
                message: "injected-private-adapter-detail".to_string(),
            });
        }
        self.restored_incremental
            .lock()
            .expect("restored incremental lock")
            .extend(changes);
        Ok(())
    }
}

async fn create_restore_fault_fixture(repository: &LocalBackupRepository) {
    let source = MockDatabase::with_full(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: vec![backup_row("users", "1", "Ada")],
    }]);
    create_full_backup(repository, &source, &MockObjectIndex, full_request())
        .await
        .expect("full fixture");
    let incremental_source = MockDatabase::with_incremental(sample_changes());
    create_incremental_backup(
        repository,
        &incremental_source,
        &MockObjectIndex,
        incremental_request(full_id()),
    )
    .await
    .expect("incremental fixture");
}

#[tokio::test]
async fn later_preparation_failure_reports_prior_stages_without_applying_failed_stage() {
    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    create_restore_fault_fixture(&repository).await;
    let mut manifest = load_manifest(&repository, incremental_id())
        .await
        .expect("manifest");
    manifest.database.compression = BackupCompression::None;
    let malformed = bytes::Bytes::from_static(b"{invalid-json}\n");
    let entry = &mut manifest.database.changes[0];
    entry.sha256_hex = bytes_sha256_hex(&malformed);
    repository
        .put_blob(&entry.content_key, malformed)
        .await
        .expect("malformed owned payload");
    // write_manifest never overwrites; replace the fixture's manifest explicitly.
    repository
        .delete_blob(&graphql_orm_backup::snapshot_manifest_key(
            manifest.snapshot_id,
        ))
        .await
        .expect("remove fixture manifest");
    write_manifest(&repository, &mut manifest)
        .await
        .expect("valid checksum for malformed payload");

    let target = MockDatabase::empty_restore_target();
    let error = restore_snapshot(
        &repository,
        &target,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("later JSON preparation fails");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("typed restore progress");
    };
    assert_eq!(progress.requested_snapshot_id, incremental_id());
    assert_eq!(progress.failed_manifest_id, Some(incremental_id()));
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert_eq!(progress.completed_manifest_ids, vec![full_id()]);
    assert!(progress.target_may_have_changed());
    assert!(matches!(*source, BackupError::Serialization(_)));
    assert_eq!(target.restored_full().len(), 1);
    assert!(target.restored_incremental().is_empty());

    let dry_target = MockDatabase::empty_restore_target();
    let error = restore_snapshot(
        &repository,
        &dry_target,
        incremental_id(),
        RestoreContext::dry_run(),
    )
    .await
    .expect_err("dry run also parses the failing stage");
    let BackupError::RestoreStageFailed { progress, .. } = error else {
        panic!("typed dry-run progress");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert!(progress.completed_manifest_ids.is_empty());
    assert!(!progress.target_may_have_changed());
    assert!(dry_target.restored_full().is_empty());
    assert!(dry_target.restored_incremental().is_empty());
}

#[tokio::test]
async fn partially_applied_stage_reports_uncertainty_and_requires_fresh_target_recovery() {
    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    create_restore_fault_fixture(&repository).await;
    let mut target = MockDatabase::empty_restore_target();
    target.fail_incremental_after_one = true;
    let error = restore_snapshot(
        &repository,
        &target,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("adapter fails after one applied change");
    assert!(
        !error
            .to_string()
            .contains("injected-private-adapter-detail")
    );
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("typed restore progress");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Apply);
    assert_eq!(progress.failed_manifest_id, Some(incremental_id()));
    assert_eq!(progress.completed_manifest_ids, vec![full_id()]);
    assert!(progress.target_may_have_changed());
    assert!(
        matches!(*source, BackupError::Database { message } if message == "injected-private-adapter-detail")
    );
    assert_eq!(target.restored_full().len(), 1);
    assert_eq!(target.restored_incremental().len(), 1);

    let retry_error = restore_snapshot(
        &repository,
        &target,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("cannot resume into the partially populated target");
    let BackupError::RestoreStageFailed { progress, source } = retry_error else {
        panic!("typed validation progress");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Validation);
    assert!(
        !progress.target_may_have_changed(),
        "this retry performed no writes"
    );
    assert!(matches!(*source, BackupError::RestoreTargetNotEmpty));
    assert_eq!(target.restored_incremental().len(), 1);

    let recovered = MockDatabase::empty_restore_target();
    restore_snapshot(
        &repository,
        &recovered,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect("restart in a fresh disposable target");
    assert_eq!(recovered.restored_full().len(), 1);
    assert_eq!(recovered.restored_incremental(), sample_changes());
}

#[tokio::test]
async fn database_stage_capacity_fails_before_apply_and_finite_override_restores() {
    use graphql_orm_backup::{BackupByteLimit, BackupCapacityLimits};
    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    create_restore_fault_fixture(&repository).await;
    // Isolate stage accounting from zstd's independently enforced window limit.
    uncompressed_stage_lengths(&repository, full_id()).await;
    uncompressed_stage_lengths(&repository, incremental_id()).await;
    let limited = repository
        .clone()
        .with_capacity_limits(BackupCapacityLimits {
            stage_bytes: BackupByteLimit::Bytes(1),
            ..BackupCapacityLimits::default()
        });
    let target = MockDatabase::empty_restore_target();
    let error = restore_snapshot(
        &limited,
        &target,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("decoded stage exceeds budget");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("typed progress for capacity failure");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert!(!progress.target_may_have_changed());
    assert!(matches!(
        *source,
        BackupError::CapacityExceeded { limit_bytes: 1 }
    ));
    assert!(target.restored_full().is_empty());
    let reviewed = repository.with_capacity_limits(BackupCapacityLimits {
        stage_bytes: BackupByteLimit::Bytes(1024 * 1024),
        ..BackupCapacityLimits::default()
    });
    restore_snapshot(
        &reviewed,
        &target,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect("reviewed finite stage budget");
    assert_eq!(target.restored_full().len(), 1);
    assert_eq!(target.restored_incremental(), sample_changes());
}

async fn uncompressed_stage_lengths(repository: &LocalBackupRepository, id: Uuid) -> Vec<u64> {
    let mut manifest = load_manifest(repository, id).await.expect("owned manifest");
    let compression = manifest.database.compression.clone();
    let mut lengths = Vec::new();
    for entry in manifest
        .database
        .tables
        .iter_mut()
        .chain(manifest.database.changes.iter_mut())
    {
        let stored = repository
            .get_blob(&entry.content_key)
            .await
            .expect("owned stage payload");
        let plain = match &compression {
            BackupCompression::None => stored.to_vec(),
            BackupCompression::Zstd => {
                graphql_orm_backup::decompress_payload(&stored).expect("owned decoded fixture")
            }
            _ => panic!("unsupported owned fixture compression"),
        };
        lengths.push(plain.len() as u64);
        entry.sha256_hex = bytes_sha256_hex(&plain);
        repository
            .put_blob(&entry.content_key, bytes::Bytes::from(plain))
            .await
            .expect("uncompressed fixture");
    }
    manifest.database.compression = BackupCompression::None;
    // write_manifest never overwrites; replace the fixture's manifest explicitly.
    repository
        .delete_blob(&graphql_orm_backup::snapshot_manifest_key(
            manifest.snapshot_id,
        ))
        .await
        .expect("remove fixture manifest");
    write_manifest(repository, &mut manifest)
        .await
        .expect("valid uncompressed manifest");
    lengths
}

#[tokio::test]
async fn stage_budget_accumulates_across_streamed_full_payloads_and_fails_closed() {
    use graphql_orm_backup::{BackupByteLimit, BackupCapacityLimits};
    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_full(vec![
        BackupTableExport {
            table_name: "users".to_string(),
            rows: vec![backup_row("users", "1", "Ada")],
        },
        BackupTableExport {
            table_name: "teams".to_string(),
            rows: vec![backup_row("teams", "2", "Core")],
        },
    ]);
    create_full_backup(&repository, &source, &MockObjectIndex, full_request())
        .await
        .expect("two payload full stage");
    let lengths = uncompressed_stage_lengths(&repository, full_id()).await;
    assert_eq!(lengths.len(), 2);
    let limit = *lengths.iter().max().expect("payload lengths");
    assert!(lengths.iter().sum::<u64>() > limit);
    let limited = repository
        .clone()
        .with_capacity_limits(BackupCapacityLimits {
            stage_bytes: BackupByteLimit::Bytes(limit),
            ..BackupCapacityLimits::default()
        });
    let target = MockDatabase::empty_restore_target();
    let dry_error = restore_snapshot(&limited, &target, full_id(), RestoreContext::dry_run())
        .await
        .expect_err("dry-run aggregate stage limit");
    let BackupError::RestoreStageFailed {
        progress: dry_progress,
        source: dry_source,
    } = dry_error
    else {
        panic!("typed capacity progress");
    };
    assert_eq!(dry_progress.phase, RestoreFailurePhase::Preparation);
    assert!(!dry_progress.target_may_have_changed());
    assert!(matches!(*dry_source, BackupError::CapacityExceeded { .. }));

    let error = restore_snapshot(
        &limited,
        &target,
        full_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("aggregate stage limit");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("typed capacity progress");
    };
    // Streaming full restore already yielded the first table before the second
    // table crossed `stage_bytes`, so apply-phase uncertainty is reported.
    assert_eq!(progress.phase, RestoreFailurePhase::Apply);
    assert!(progress.target_may_have_changed());
    assert!(matches!(*source, BackupError::CapacityExceeded { .. }));
    assert!(target.restored_full().is_empty());
    let exact = repository.with_capacity_limits(BackupCapacityLimits {
        stage_bytes: BackupByteLimit::Bytes(lengths.iter().sum()),
        ..BackupCapacityLimits::default()
    });
    restore_snapshot(&exact, &target, full_id(), RestoreContext::empty_database())
        .await
        .expect("exact aggregate boundary fits");
    assert_eq!(target.restored_full().len(), 2);
}

#[tokio::test]
async fn stage_budget_resets_between_manifests_and_later_capacity_failure_reports_prior_apply() {
    use graphql_orm_backup::{BackupByteLimit, BackupCapacityLimits};
    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    create_restore_fault_fixture(&repository).await;
    let full_bytes: u64 = uncompressed_stage_lengths(&repository, full_id())
        .await
        .iter()
        .sum();
    let incremental_bytes: u64 = uncompressed_stage_lengths(&repository, incremental_id())
        .await
        .iter()
        .sum();
    assert!(incremental_bytes > full_bytes);
    let per_stage = full_bytes.max(incremental_bytes);
    let reset = repository
        .clone()
        .with_capacity_limits(BackupCapacityLimits {
            stage_bytes: BackupByteLimit::Bytes(per_stage),
            ..BackupCapacityLimits::default()
        });
    let complete = MockDatabase::empty_restore_target();
    restore_snapshot(
        &reset,
        &complete,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect("each stage fits although whole chain exceeds cap");
    assert_eq!(complete.restored_incremental(), sample_changes());
    let limited = repository.with_capacity_limits(BackupCapacityLimits {
        stage_bytes: BackupByteLimit::Bytes(full_bytes),
        ..BackupCapacityLimits::default()
    });
    let partial = MockDatabase::empty_restore_target();
    let error = restore_snapshot(
        &limited,
        &partial,
        incremental_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("later stage exceeds cap");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("typed later capacity progress");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert_eq!(progress.completed_manifest_ids, vec![full_id()]);
    assert!(progress.target_may_have_changed());
    assert!(matches!(*source, BackupError::CapacityExceeded { .. }));
    assert_eq!(progress.failed_manifest_id, Some(incremental_id()));
    assert_eq!(partial.restored_full().len(), 1);
    assert!(partial.restored_incremental().is_empty());
    let dry = MockDatabase::empty_restore_target();
    let error = restore_snapshot(&limited, &dry, incremental_id(), RestoreContext::dry_run())
        .await
        .expect_err("dry run capacity failure");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("typed dry-run progress");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert_eq!(progress.failed_manifest_id, Some(incremental_id()));
    assert!(progress.completed_manifest_ids.is_empty());
    assert!(!progress.target_may_have_changed());
    assert!(matches!(*source, BackupError::CapacityExceeded { .. }));
    assert!(dry.restored_full().is_empty());
    assert!(dry.restored_incremental().is_empty());
}

#[tokio::test]
async fn incremental_backup_enforces_parent_metadata_equality() {
    use graphql_orm_backup::{
        BackupSnapshotConfig, create_full_backup_with_config, create_incremental_backup_with_config,
    };

    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_full(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: vec![backup_row("users", "1", "Ada")],
    }]);

    // 1. Legacy full backup with no metadata -> incremental that enables metadata must fail.
    create_full_backup(&repository, &source, &MockObjectIndex, full_request())
        .await
        .expect("full backup without metadata");

    let inc_source = MockDatabase::with_incremental(sample_changes());
    let enabled_config = BackupSnapshotConfig::new().with_metadata_entry(
        "com.example.module/schema-identity",
        r#"{"version":"1.0.0"}"#,
    );
    let err = create_incremental_backup_with_config(
        &repository,
        &inc_source,
        &MockObjectIndex,
        incremental_request(full_id()),
        &enabled_config,
    )
    .await
    .expect_err("enabling metadata on an existing chain must require a new full backup");
    assert!(
        matches!(err, BackupError::InvalidManifestChain { .. }),
        "expected InvalidManifestChain, got {err:?}"
    );

    // 2. New full backup with metadata -> incremental with identical metadata succeeds.
    let full_v2_id = Uuid::parse_str("33333333-3333-4333-8333-333333333333").expect("uuid");
    let mut full_v2_req = full_request();
    full_v2_req.snapshot_id = full_v2_id;
    let full_v2 = create_full_backup_with_config(
        &repository,
        &source,
        &MockObjectIndex,
        full_v2_req,
        &enabled_config,
    )
    .await
    .expect("full backup with metadata");
    assert_eq!(
        full_v2
            .manifest
            .metadata
            .get("com.example.module/schema-identity")
            .map(String::as_str),
        Some(r#"{"version":"1.0.0"}"#)
    );

    let inc_v2_id = Uuid::parse_str("44444444-4444-4444-8444-444444444444").expect("uuid");
    let mut inc_v2_req = incremental_request(full_v2_id);
    inc_v2_req.snapshot_id = inc_v2_id;
    let inc_v2 = create_incremental_backup_with_config(
        &repository,
        &inc_source,
        &MockObjectIndex,
        inc_v2_req,
        &enabled_config,
    )
    .await
    .expect("incremental with matching metadata must succeed");
    assert_eq!(inc_v2.manifest.metadata, full_v2.manifest.metadata);

    // 3. Changing metadata on the next incremental must fail closed.
    let inc_v3_id = Uuid::parse_str("55555555-5555-4555-8555-555555555555").expect("uuid");
    let mut inc_v3_req = incremental_request(inc_v2_id);
    inc_v3_req.snapshot_id = inc_v3_id;
    let changed_config = BackupSnapshotConfig::new().with_metadata_entry(
        "com.example.module/schema-identity",
        r#"{"version":"1.1.0"}"#,
    );
    let err = create_incremental_backup_with_config(
        &repository,
        &inc_source,
        &MockObjectIndex,
        inc_v3_req,
        &changed_config,
    )
    .await
    .expect_err("changing metadata across an incremental chain must be rejected");
    assert!(
        matches!(err, BackupError::InvalidManifestChain { .. }),
        "expected InvalidManifestChain, got {err:?}"
    );
}

fn test_manifest_authenticator() -> graphql_orm_backup::ManifestAuthenticator {
    graphql_orm_backup::ManifestAuthenticator::new(
        graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).expect("test manifest key"),
    )
    .with_repository_identity(uuid::Uuid::from_u128(1))
}
