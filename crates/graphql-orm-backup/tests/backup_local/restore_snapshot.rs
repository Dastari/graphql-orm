//! Full-snapshot restore, target preflight, and object verification.

// `LocalBackupRepository::new` does not exist on Windows; see
// `new_trusted_windows_root`.
#![cfg(not(windows))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm_backup::{
    BackupChangeExport, BackupError, BackupObjectIndex, BackupObjectRef, BackupRepository,
    BackupRow, BackupTableExport, FullBackupRequest, GraphqlOrmBackupAdapter,
    GraphqlOrmBackupSchema, LocalBackupRepository, RestoreContext, RestoreFailurePhase,
    RestoreObjectSink, bytes_sha256_hex, create_full_backup, object_content_key, restore_objects,
    restore_snapshot,
};
use serde_json::{Map, Value};
use tempfile::TempDir;
use uuid::Uuid;

#[tokio::test]
async fn restore_snapshot_round_trips_full_backup_rows() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let rows = vec![
        backup_row("users", "1", &[("name", "Ada")]),
        backup_row("users", "2", &[("name", "Grace")]),
    ];
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: rows.clone(),
    }]);
    let objects = MockObjectIndex::default();

    create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("create full backup");

    let target = MockDatabase::empty_restore_target();
    let result = restore_snapshot(
        &repository,
        &target,
        snapshot_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect("restore snapshot");

    assert_eq!(result.manifest_chain_len, 1);
    assert_eq!(result.full_table_count, 1);
    assert_eq!(result.full_row_count, 2);
    assert_eq!(
        target.restored_full(),
        vec![BackupTableExport {
            table_name: "users".to_string(),
            rows,
        }]
    );
}

#[tokio::test]
async fn restore_snapshot_dry_run_validates_and_parses_without_applying() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: vec![backup_row("users", "1", &[("name", "Ada")])],
    }]);
    let objects = MockObjectIndex::default();

    create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("create full backup");

    let target = MockDatabase::non_empty_restore_target();
    let result = restore_snapshot(
        &repository,
        &target,
        snapshot_id(),
        RestoreContext::dry_run(),
    )
    .await
    .expect("dry-run restore");

    assert_eq!(result.full_row_count, 1);
    assert!(target.restored_full().is_empty());
}

#[tokio::test]
async fn restore_snapshot_refuses_non_empty_empty_database_target() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: Vec::new(),
    }]);
    let objects = MockObjectIndex::default();

    create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("create full backup");

    let target = MockDatabase::non_empty_restore_target();
    let err = restore_snapshot(
        &repository,
        &target,
        snapshot_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("non-empty target rejected");

    assert!(matches!(
        validation_source(err),
        BackupError::RestoreTargetNotEmpty
    ));
    assert!(target.restored_full().is_empty());
}

#[tokio::test]
async fn restore_snapshot_rejects_schema_hash_mismatch_before_target_checks_or_writes() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: vec![backup_row("users", "1", &[("name", "Ada")])],
    }]);
    let objects = MockObjectIndex::default();
    create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("create full backup");

    let target = MockDatabase::with_schema("sqlite", "different-schema-hash");
    let err = restore_snapshot(
        &repository,
        &target,
        snapshot_id(),
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("schema mismatch rejected");

    assert!(matches!(
        validation_source(err),
        BackupError::RestoreSchemaMismatch {
            backup_backend,
            backup_schema_hash,
            target_backend,
            target_schema_hash,
        } if backup_backend == "sqlite"
            && backup_schema_hash == "schema-hash"
            && target_backend == "sqlite"
            && target_schema_hash == "different-schema-hash"
    ));
    assert_eq!(target.restore_target_check_count(), 0);
    assert!(target.restored_full().is_empty());
}

#[tokio::test]
async fn restore_snapshot_rejects_backend_mismatch_during_dry_run() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: Vec::new(),
    }]);
    let objects = MockObjectIndex::default();
    create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("create full backup");

    let target = MockDatabase::with_schema("postgres", "schema-hash");
    let err = restore_snapshot(
        &repository,
        &target,
        snapshot_id(),
        RestoreContext::dry_run(),
    )
    .await
    .expect_err("backend mismatch rejected");

    assert!(matches!(
        validation_source(err),
        BackupError::RestoreSchemaMismatch { .. }
    ));
    assert!(target.restored_full().is_empty());
}

#[tokio::test]
async fn restore_objects_loads_verified_object_bytes_into_sink() {
    let temp = TempDir::new().expect("temp dir");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let object_bytes = Bytes::from_static(b"object");
    let object_hash = bytes_sha256_hex(&object_bytes);
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: Vec::new(),
    }]);
    let objects = MockObjectIndex {
        objects: vec![BackupObjectRef {
            object_id: object_id(),
            storage_key: "objects/original.txt".to_string(),
            sha256_hex: object_hash.clone(),
            size_bytes: object_bytes.len() as u64,
            mime_type: Some("text/plain".to_string()),
        }],
        bytes: vec![object_bytes.clone()],
    };

    let result = create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("create full backup");
    assert!(
        repository
            .blob_exists(&object_content_key(&object_hash))
            .await
            .expect("exists")
    );

    let sink = RecordingObjectSink::default();
    restore_objects(&repository, &result.manifest, &sink)
        .await
        .expect("restore objects");

    assert_eq!(
        sink.restored(),
        vec![(objects.objects[0].clone(), object_bytes)]
    );
}

fn backup_request() -> FullBackupRequest {
    FullBackupRequest {
        snapshot_id: snapshot_id(),
        created_at: 1_775_174_400,
        app_id: "example-app".to_string(),
        app_version: "0.1.0".to_string(),
    }
}

fn backup_row(table_name: &str, primary_key: &str, values: &[(&str, &str)]) -> BackupRow {
    let mut row_values = Map::new();
    for (key, value) in values {
        row_values.insert((*key).to_string(), Value::String((*value).to_string()));
    }

    BackupRow {
        table_name: table_name.to_string(),
        primary_key: primary_key.to_string(),
        row_hash: bytes_sha256_hex(primary_key.as_bytes()),
        values: row_values,
    }
}

fn snapshot_id() -> Uuid {
    Uuid::parse_str("bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb").expect("valid uuid")
}

fn object_id() -> Uuid {
    Uuid::parse_str("aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").expect("valid uuid")
}

#[derive(Default)]
struct MockObjectIndex {
    objects: Vec<BackupObjectRef>,
    bytes: Vec<Bytes>,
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

    async fn objects_from_full_export(
        &self,
        _: &[graphql_orm_backup::BackupTableExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        self.list_objects_for_full_backup().await
    }

    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(self.objects.clone())
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn load_object(&self, object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        let index = self
            .objects
            .iter()
            .position(|candidate| candidate.object_id == object.object_id)
            .expect("object exists");
        Ok(self.bytes[index].clone())
    }
}

#[derive(Clone)]
struct MockDatabase {
    tables: Vec<BackupTableExport>,
    target_is_empty: bool,
    schema: GraphqlOrmBackupSchema,
    restore_target_checks: Arc<AtomicUsize>,
    restored_full: Arc<Mutex<Vec<BackupTableExport>>>,
    restored_schemas: Arc<Mutex<Vec<GraphqlOrmBackupSchema>>>,
    restored_incremental: Arc<Mutex<Vec<BackupChangeExport>>>,
}

impl MockDatabase {
    fn with_tables(tables: Vec<BackupTableExport>) -> Self {
        Self {
            tables,
            target_is_empty: true,
            schema: GraphqlOrmBackupSchema {
                backend: "sqlite".to_string(),
                migration_version: "20260514000000".to_string(),
                schema_hash: "schema-hash".to_string(),
            },
            restore_target_checks: Arc::default(),
            restored_full: Arc::default(),
            restored_schemas: Arc::default(),
            restored_incremental: Arc::default(),
        }
    }

    fn with_schema(backend: &str, schema_hash: &str) -> Self {
        let mut database = Self::with_tables(Vec::new());
        database.schema.backend = backend.to_string();
        database.schema.schema_hash = schema_hash.to_string();
        database
    }

    fn empty_restore_target() -> Self {
        Self::with_tables(Vec::new())
    }

    fn non_empty_restore_target() -> Self {
        Self {
            target_is_empty: false,
            ..Self::with_tables(Vec::new())
        }
    }

    fn restored_full(&self) -> Vec<BackupTableExport> {
        self.restored_full
            .lock()
            .expect("restored full lock")
            .clone()
    }

    fn restore_target_check_count(&self) -> usize {
        self.restore_target_checks.load(Ordering::SeqCst)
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
        Ok(self.schema.clone())
    }

    async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
        self.restore_target_checks.fetch_add(1, Ordering::SeqCst);
        Ok(self.target_is_empty)
    }

    async fn export_full(&self) -> Result<Vec<BackupTableExport>, BackupError> {
        Ok(self.tables.clone())
    }

    async fn export_incremental(
        &self,
        _parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupChangeExport>, BackupError> {
        Ok(Vec::new())
    }

    async fn restore_full(
        &self,
        backup_schema: GraphqlOrmBackupSchema,
        export: Vec<BackupTableExport>,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.restored_schemas
            .lock()
            .expect("restored schemas lock")
            .push(backup_schema);
        self.restored_full
            .lock()
            .expect("restored full lock")
            .extend(export);
        Ok(())
    }

    async fn restore_incremental(
        &self,
        changes: Vec<BackupChangeExport>,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.restored_incremental
            .lock()
            .expect("restored incremental lock")
            .extend(changes);
        Ok(())
    }
}

#[derive(Default)]
struct RecordingObjectSink {
    restored: Arc<Mutex<Vec<(BackupObjectRef, Bytes)>>>,
}

impl RecordingObjectSink {
    fn restored(&self) -> Vec<(BackupObjectRef, Bytes)> {
        self.restored.lock().expect("restored lock").clone()
    }
}

#[async_trait]
impl RestoreObjectSink for RecordingObjectSink {
    async fn restore_object(
        &self,
        object: BackupObjectRef,
        bytes: Bytes,
    ) -> Result<(), BackupError> {
        self.restored
            .lock()
            .expect("restored lock")
            .push((object, bytes));
        Ok(())
    }
}

fn validation_source(error: BackupError) -> BackupError {
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("restore errors must identify their failure boundary");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Validation);
    assert!(progress.completed_manifest_ids.is_empty());
    assert!(!progress.target_may_have_changed());
    *source
}

#[tokio::test]
async fn object_sizes_are_observed_for_new_deduplicated_and_historical_restores() {
    use graphql_orm_backup::{
        CompactChainRequest, compact_chain, load_manifest, verify_manifest_and_objects,
        write_manifest,
    };
    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let object_bytes = Bytes::from_static(b"actual object bytes");
    let actual_size = object_bytes.len() as u64;
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "users".to_string(),
        rows: Vec::new(),
    }]);
    let mut objects = MockObjectIndex {
        objects: vec![BackupObjectRef {
            object_id: object_id(),
            storage_key: "objects/owned".to_string(),
            sha256_hex: bytes_sha256_hex(&object_bytes),
            size_bytes: 1,
            mime_type: None,
        }],
        bytes: vec![object_bytes.clone()],
    };
    let first = create_full_backup(&repository, &source, &objects, backup_request())
        .await
        .expect("new object with understated metadata");
    assert_eq!(first.manifest.objects[0].size_bytes, actual_size);
    objects.objects[0].size_bytes = 999_999;
    let mut second_request = backup_request();
    second_request.snapshot_id = Uuid::new_v4();
    let second = create_full_backup(&repository, &source, &objects, second_request)
        .await
        .expect("deduplicated content with overstated metadata");
    assert_eq!(second.manifest.objects[0].size_bytes, actual_size);
    assert_eq!(
        second.manifest.objects[0].content_key,
        first.manifest.objects[0].content_key
    );

    // Historical valid-content manifests remain readable without rewriting them.
    let mut historical = first.manifest;
    historical.objects[0].size_bytes = u64::MAX;
    // write_manifest never overwrites; replace the fixture's manifest explicitly.
    repository
        .delete_blob(&graphql_orm_backup::snapshot_manifest_key(
            historical.snapshot_id,
        ))
        .await
        .expect("remove fixture manifest");
    write_manifest(&repository, &mut historical)
        .await
        .expect("historical advisory size fixture");
    let rotated_key = graphql_orm_backup::ManifestKey::from_bytes(&[9; 32]).unwrap();
    let rotated = LocalBackupRepository::new(temp.path()).with_manifest_authenticator(
        graphql_orm_backup::ManifestAuthenticator::new(rotated_key.clone())
            .with_repository_identity(Uuid::from_u128(1))
            .with_previous_key(graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).unwrap())
            .with_object_size_limits_for_key(&rotated_key)
            .expect("designate current key"),
    );
    let mut understated = historical.clone();
    understated.objects[0].size_bytes = 1;
    graphql_orm_backup::authenticate_manifest(&test_manifest_authenticator(), &mut understated)
        .expect("understated historical size fixture");
    for manifest in [&historical, &understated] {
        verify_manifest_and_objects(&rotated, manifest)
            .await
            .expect("old keys retain advisory sizes across rotation");
        let sink = RecordingObjectSink::default();
        restore_objects(&rotated, manifest, &sink)
            .await
            .expect("normalize size before custom sink");
        let received = sink.restored();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].0.size_bytes, actual_size);
        assert_eq!(received[0].1, object_bytes);
    }
    let compacted = compact_chain(
        &rotated,
        CompactChainRequest {
            snapshot_id: Uuid::new_v4(),
            source_snapshot_id: historical.snapshot_id,
            created_at: 1_775_174_500,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect("compact historical size metadata");
    assert_eq!(compacted.manifest.objects[0].size_bytes, actual_size);
    assert_eq!(
        load_manifest(&repository, historical.snapshot_id)
            .await
            .expect("original manifest unchanged")
            .objects[0]
            .size_bytes,
        u64::MAX
    );
}

struct VersionedObjectRepository {
    key: String,
    preflight_chunks: Vec<Bytes>,
    restore_chunks: Vec<Bytes>,
    reads: AtomicUsize,
    chunks_read: Arc<AtomicUsize>,
    authenticator: graphql_orm_backup::ManifestAuthenticator,
    size_hint: Option<u64>,
    /// Object restore holds the repository lock.
    lock: std::sync::Mutex<Option<Bytes>>,
}

#[async_trait]
impl BackupRepository for VersionedObjectRepository {
    fn manifest_authenticator(&self) -> Option<&graphql_orm_backup::ManifestAuthenticator> {
        Some(&self.authenticator)
    }
    async fn get_blob_stream(
        &self,
        key: &str,
    ) -> Result<graphql_orm_storage::StorageByteStream, BackupError> {
        if key == graphql_orm_backup::REPOSITORY_LOCK_KEY {
            let lock = self.lock.lock().expect("lock").clone();
            return lock
                .map(graphql_orm_storage::StorageByteStream::from_bytes)
                .ok_or_else(|| BackupError::MissingBlob {
                    key: key.to_string(),
                });
        }
        if key == graphql_orm_backup::REPOSITORY_ID_KEY {
            return Ok(graphql_orm_storage::StorageByteStream::from_bytes(
                Bytes::from(Uuid::from_u128(1).to_string()),
            ));
        }
        assert_eq!(key, self.key);
        let chunks = if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
            self.preflight_chunks.clone()
        } else {
            self.restore_chunks.clone()
        };
        let chunks_read = Arc::clone(&self.chunks_read);
        let stream = futures_util::stream::iter(chunks.into_iter().map(move |chunk| {
            chunks_read.fetch_add(1, Ordering::SeqCst);
            Ok(chunk)
        }));
        Ok(match self.size_hint {
            Some(hint) => {
                graphql_orm_storage::StorageByteStream::with_size_hint(Box::pin(stream), hint)
            }
            None => graphql_orm_storage::StorageByteStream::new(Box::pin(stream)),
        })
    }

    async fn get_blob(&self, _: &str) -> Result<Bytes, BackupError> {
        panic!("restore must use the native stream")
    }
    async fn put_blob(&self, _: &str, _: Bytes) -> Result<(), BackupError> {
        panic!("read-only fixture")
    }
    async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
        assert_eq!(key, graphql_orm_backup::REPOSITORY_LOCK_KEY);
        let mut lock = self.lock.lock().expect("lock");
        Ok(lock.is_none() && lock.replace(body).is_none())
    }
    async fn delete_blob_once(&self, key: &str) -> Result<(), BackupError> {
        assert_eq!(key, graphql_orm_backup::REPOSITORY_LOCK_KEY);
        self.lock.lock().expect("lock").take();
        Ok(())
    }
    async fn blob_exists(&self, _: &str) -> Result<bool, BackupError> {
        panic!("read-only fixture")
    }
    async fn list_blobs(&self, _: &str) -> Result<Vec<String>, BackupError> {
        panic!("read-only fixture")
    }
    async fn delete_blob(&self, _: &str) -> Result<(), BackupError> {
        panic!("read-only fixture")
    }
}

async fn manifest_for_object_restore(
    repository: &LocalBackupRepository,
    bytes: Bytes,
) -> graphql_orm_backup::BackupSnapshotManifest {
    let objects = MockObjectIndex {
        objects: vec![BackupObjectRef {
            object_id: object_id(),
            storage_key: "objects/owned".to_string(),
            sha256_hex: bytes_sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
            mime_type: None,
        }],
        bytes: vec![bytes],
    };
    create_full_backup(
        repository,
        &MockDatabase::with_tables(Vec::new()),
        &objects,
        backup_request(),
    )
    .await
    .expect("owned object manifest")
    .manifest
}

#[tokio::test]
async fn changed_content_after_size_preflight_never_reaches_the_sink() {
    let temp = TempDir::new().expect("owned repository");
    let original = Bytes::from_static(b"original");
    let replacement = Bytes::from_static(b"replacement is longer");
    let manifest = manifest_for_object_restore(
        &LocalBackupRepository::new(temp.path())
            .with_manifest_authenticator(test_manifest_authenticator()),
        original.clone(),
    )
    .await;
    let repository = VersionedObjectRepository {
        key: manifest.objects[0].content_key.clone(),
        preflight_chunks: vec![original.clone()],
        restore_chunks: vec![replacement.clone()],
        reads: AtomicUsize::new(0),
        chunks_read: Arc::default(),
        authenticator: test_manifest_authenticator(),
        size_hint: None,
        lock: std::sync::Mutex::default(),
    };
    let sink = RecordingObjectSink::default();

    let error = restore_objects(&repository, &manifest, &sink)
        .await
        .expect_err("second read must retain checksum verification");

    assert!(
        matches!(error, BackupError::ChecksumMismatch { expected, actual, .. }
        if expected == bytes_sha256_hex(&original) && actual == bytes_sha256_hex(&replacement))
    );
    assert_eq!(repository.reads.load(Ordering::SeqCst), 2);
    // The stream fails at its end on a digest mismatch, so the buffered sink
    // never receives the second version.
    assert!(sink.restored().is_empty());
}

#[tokio::test]
async fn corrupt_object_preflight_rejects_before_invoking_sink() {
    let temp = TempDir::new().expect("owned repository");
    let original = Bytes::from_static(b"original");
    let manifest = manifest_for_object_restore(
        &LocalBackupRepository::new(temp.path())
            .with_manifest_authenticator(test_manifest_authenticator()),
        original.clone(),
    )
    .await;
    let corrupt = Bytes::from_static(b"corrupt");
    let repository = VersionedObjectRepository {
        key: manifest.objects[0].content_key.clone(),
        preflight_chunks: vec![corrupt.clone()],
        restore_chunks: vec![original.clone()],
        reads: AtomicUsize::new(0),
        chunks_read: Arc::default(),
        authenticator: test_manifest_authenticator(),
        size_hint: None,
        lock: std::sync::Mutex::default(),
    };
    let sink = RecordingObjectSink::default();

    let error = restore_objects(&repository, &manifest, &sink)
        .await
        .expect_err("preflight content must verify before any sink write");

    assert!(
        matches!(error, BackupError::ChecksumMismatch { expected, actual, .. }
        if expected == bytes_sha256_hex(&original) && actual == bytes_sha256_hex(&corrupt))
    );
    assert_eq!(repository.reads.load(Ordering::SeqCst), 1);
    assert!(sink.restored().is_empty());
}

fn test_manifest_authenticator() -> graphql_orm_backup::ManifestAuthenticator {
    graphql_orm_backup::ManifestAuthenticator::new(
        graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).expect("test manifest key"),
    )
    .with_repository_identity(uuid::Uuid::from_u128(1))
}

#[tokio::test]
async fn authenticated_object_cap_rejects_trailing_bytes_and_caps_reads_at_the_signed_boundary() {
    use graphql_orm_backup::{verify_manifest_and_objects, verify_object_checksums};

    let temp = TempDir::new().expect("owned repository");
    let authenticator = test_manifest_authenticator();
    let original = Bytes::from_static(b"original");
    let manifest = manifest_for_object_restore(
        &LocalBackupRepository::new(temp.path()).with_manifest_authenticator(authenticator.clone()),
        original.clone(),
    )
    .await;
    let key = graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).unwrap();
    let mut repository = VersionedObjectRepository {
        key: manifest.objects[0].content_key.clone(),
        preflight_chunks: vec![original.slice(..4), original.slice(4..)],
        restore_chunks: vec![original.clone()],
        reads: AtomicUsize::new(0),
        chunks_read: Arc::default(),
        authenticator: authenticator
            .with_object_size_limits_for_key(&key)
            .expect("designate current key"),
        size_hint: None,
        lock: Mutex::default(),
    };
    let result = verify_manifest_and_objects(&repository, &manifest).await;
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 2);
    result.expect("the exact authenticated payload verifies");

    repository.reads.store(0, Ordering::SeqCst);
    repository.chunks_read.store(0, Ordering::SeqCst);
    let sink = RecordingObjectSink::default();
    let result = restore_objects(&repository, &manifest, &sink).await;
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 3);
    result.expect("the exact authenticated payload restores");
    assert_eq!(repository.reads.load(Ordering::SeqCst), 2);
    assert_eq!(sink.restored()[0].1, original);

    // Trailing chunks after an exact boundary are rejected without reading further chunks.
    repository.preflight_chunks = vec![
        original.slice(..4),
        original.slice(4..),
        Bytes::from_static(b"tail"),
        Bytes::from_static(b"unread"),
    ];
    repository.restore_chunks = vec![
        original.clone(),
        Bytes::from_static(b"tail"),
        Bytes::from_static(b"unread"),
    ];
    repository.reads.store(0, Ordering::SeqCst);
    repository.chunks_read.store(0, Ordering::SeqCst);
    assert!(matches!(
        verify_manifest_and_objects(&repository, &manifest).await,
        Err(BackupError::CapacityExceeded { limit_bytes: 8 })
    ));
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 3);

    repository.reads.store(0, Ordering::SeqCst);
    repository.chunks_read.store(0, Ordering::SeqCst);
    let sink = RecordingObjectSink::default();
    assert!(matches!(
        restore_objects(&repository, &manifest, &sink).await,
        Err(BackupError::CapacityExceeded { limit_bytes: 8 })
    ));
    assert_eq!(repository.reads.load(Ordering::SeqCst), 1);
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 3);
    assert!(sink.restored().is_empty());

    // Without the opt-in bound, trailing bytes fail with ChecksumMismatch.
    repository.preflight_chunks = vec![
        original.slice(..4),
        original.slice(4..),
        Bytes::from_static(b"tail"),
    ];
    repository.reads.store(0, Ordering::SeqCst);
    repository.chunks_read.store(0, Ordering::SeqCst);
    assert!(matches!(
        verify_object_checksums(&repository, &manifest).await,
        Err(BackupError::ChecksumMismatch { .. })
    ));
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 3);

    // Trailing chunks on the second (sink) read are rejected before reaching the sink.
    repository.preflight_chunks = vec![original.slice(..4), original.slice(4..)];
    repository.restore_chunks = vec![
        original.clone(),
        Bytes::from_static(b"tail"),
        Bytes::from_static(b"unread"),
    ];
    repository.reads.store(0, Ordering::SeqCst);
    repository.chunks_read.store(0, Ordering::SeqCst);
    let sink = RecordingObjectSink::default();
    assert!(matches!(
        restore_objects(&repository, &manifest, &sink).await,
        Err(BackupError::CapacityExceeded { limit_bytes: 8 })
    ));
    assert_eq!(repository.reads.load(Ordering::SeqCst), 2);
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 4);
    assert!(sink.restored().is_empty());

    // A chunk that straddles the boundary is rejected before it reaches the sink.
    repository.restore_chunks = vec![
        Bytes::from_static(b"original-tail"),
        Bytes::from_static(b"unread"),
    ];
    repository.reads.store(0, Ordering::SeqCst);
    repository.chunks_read.store(0, Ordering::SeqCst);
    let sink = RecordingObjectSink::default();
    assert!(matches!(
        restore_objects(&repository, &manifest, &sink).await,
        Err(BackupError::CapacityExceeded { limit_bytes: 8 })
    ));
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 3);
    assert!(sink.restored().is_empty());

    repository.size_hint = Some(9);
    repository.chunks_read.store(0, Ordering::SeqCst);
    assert!(matches!(
        verify_manifest_and_objects(&repository, &manifest).await,
        Err(BackupError::CapacityExceeded { limit_bytes: 8 })
    ));
    assert_eq!(repository.chunks_read.load(Ordering::SeqCst), 0);
}

struct UnhintedChunkedLocalRepository {
    inner: LocalBackupRepository,
    rechunk_size: Option<usize>,
    append_on_second_read: Option<(String, std::path::PathBuf, Vec<u8>)>,
    object_reads: AtomicUsize,
}

impl UnhintedChunkedLocalRepository {
    fn new(inner: LocalBackupRepository, rechunk_size: Option<usize>) -> Self {
        Self {
            inner,
            rechunk_size,
            append_on_second_read: None,
            object_reads: AtomicUsize::new(0),
        }
    }

    fn with_append_on_second_read(
        mut self,
        content_key: String,
        path: std::path::PathBuf,
        trailing: Vec<u8>,
    ) -> Self {
        self.append_on_second_read = Some((content_key, path, trailing));
        self
    }
}

#[async_trait]
impl BackupRepository for UnhintedChunkedLocalRepository {
    fn capacity_limits(&self) -> graphql_orm_backup::BackupCapacityLimits {
        self.inner.capacity_limits()
    }

    fn manifest_authenticator(&self) -> Option<&graphql_orm_backup::ManifestAuthenticator> {
        self.inner.manifest_authenticator()
    }

    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        self.inner.put_blob(key, body).await
    }

    async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
        self.inner.put_blob_if_absent(key, body).await
    }

    async fn put_blob_stream(
        &self,
        key: &str,
        body: graphql_orm_storage::StorageByteStream,
    ) -> Result<(), BackupError> {
        self.inner.put_blob_stream(key, body).await
    }

    async fn put_blob_stream_if_absent(
        &self,
        key: &str,
        body: graphql_orm_storage::StorageByteStream,
    ) -> Result<bool, BackupError> {
        self.inner.put_blob_stream_if_absent(key, body).await
    }

    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        self.inner.get_blob(key).await
    }

    async fn get_blob_stream(
        &self,
        key: &str,
    ) -> Result<graphql_orm_storage::StorageByteStream, BackupError> {
        if let Some((target_key, path, trailing)) = &self.append_on_second_read
            && key == target_key
            && self.object_reads.fetch_add(1, Ordering::SeqCst) == 1
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .expect("open real local blob for append");
            file.write_all(trailing)
                .expect("append trailing bytes to real local blob");
        }
        let stream = self.inner.get_blob_stream(key).await?;
        let Some(chunk_size) = self.rechunk_size else {
            return Ok(graphql_orm_storage::StorageByteStream::new(
                stream.into_inner(),
            ));
        };
        use futures_util::StreamExt;
        let mut inner = stream.into_inner();
        let mut chunks = Vec::new();
        let mut pending = Vec::new();
        while let Some(chunk) = inner.next().await {
            let chunk = chunk?;
            pending.extend_from_slice(&chunk);
            while pending.len() >= chunk_size {
                let tail = pending.split_off(chunk_size);
                chunks.push(Ok(Bytes::from(pending)));
                pending = tail;
            }
        }
        if !pending.is_empty() {
            chunks.push(Ok(Bytes::from(pending)));
        }
        Ok(graphql_orm_storage::StorageByteStream::new(Box::pin(
            futures_util::stream::iter(chunks),
        )))
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
        self.inner.blob_exists(key).await
    }

    async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, BackupError> {
        self.inner.list_blobs(prefix).await
    }

    async fn delete_blob(&self, key: &str) -> Result<(), BackupError> {
        self.inner.delete_blob(key).await
    }

    async fn delete_blob_once(&self, key: &str) -> Result<(), BackupError> {
        self.inner.delete_blob_once(key).await
    }
}

struct RecordingChunkSink {
    bytes_forwarded: Mutex<Vec<u8>>,
}

impl RecordingChunkSink {
    fn new() -> Self {
        Self {
            bytes_forwarded: Mutex::new(Vec::new()),
        }
    }

    fn forwarded_len(&self) -> usize {
        self.bytes_forwarded.lock().expect("bytes").len()
    }
}

#[async_trait]
impl RestoreObjectSink for RecordingChunkSink {
    async fn restore_object(&self, _: BackupObjectRef, _: Bytes) -> Result<(), BackupError> {
        panic!("sink must receive streamed object")
    }

    async fn restore_object_stream(
        &self,
        _: BackupObjectRef,
        body: graphql_orm_storage::StorageByteStream,
    ) -> Result<(), BackupError> {
        use futures_util::StreamExt;
        let mut stream = body.into_inner();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            self.bytes_forwarded
                .lock()
                .expect("bytes")
                .extend_from_slice(&chunk);
        }
        Ok(())
    }
}

fn pattern_bytes(len: usize) -> Bytes {
    Bytes::from(
        (0..len)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(7)) & 0xff) as u8)
            .collect::<Vec<u8>>(),
    )
}

fn enforcing_manifest_authenticator() -> graphql_orm_backup::ManifestAuthenticator {
    let key = graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).expect("test manifest key");
    graphql_orm_backup::ManifestAuthenticator::new(key.clone())
        .with_repository_identity(Uuid::from_u128(1))
        .with_object_size_limits_for_key(&key)
        .expect("designate current key")
}

#[tokio::test]
async fn trailing_bytes_rejected_across_verify_restore_and_compaction_on_local_files() {
    use graphql_orm_backup::{
        BlobStoreRestoreObjectSink, CompactChainRequest, RestoreKeyScope, compact_chain,
        load_manifest, snapshot_manifest_key, verify_manifest_and_objects,
    };
    use graphql_orm_storage::{BlobStore, LocalStorageBackend};
    use std::io::Write;

    for size in [0usize, 8_000, 8_192, 65_536] {
        let temp = TempDir::new().expect("owned repository");
        let repository = LocalBackupRepository::new(temp.path())
            .with_manifest_authenticator(enforcing_manifest_authenticator());
        let original = pattern_bytes(size);
        let source = MockDatabase::with_tables(vec![BackupTableExport {
            table_name: "items".to_string(),
            rows: vec![backup_row("items", "1", &[("name", "alpha")])],
        }]);
        let objects = MockObjectIndex {
            objects: vec![BackupObjectRef {
                object_id: object_id(),
                storage_key: format!("objects/blob-{size}.bin"),
                sha256_hex: bytes_sha256_hex(&original),
                size_bytes: size as u64,
                mime_type: Some("application/octet-stream".to_string()),
            }],
            bytes: vec![original.clone()],
        };
        let created = create_full_backup(&repository, &source, &objects, backup_request())
            .await
            .expect("create full backup");
        let manifest = created.manifest;
        assert_eq!(manifest.objects[0].size_bytes, size as u64);

        // Untampered object verifies and compacts with its true size.
        verify_manifest_and_objects(&repository, &manifest)
            .await
            .expect("untampered local object verifies");
        let clean_compacted = compact_chain(
            &repository,
            CompactChainRequest {
                snapshot_id: Uuid::new_v4(),
                source_snapshot_id: manifest.snapshot_id,
                created_at: 1_775_174_500,
                app_id: "example-app".to_string(),
                app_version: "0.1.0".to_string(),
            },
        )
        .await
        .expect("untampered chain compacts");
        assert_eq!(clean_compacted.manifest.objects[0].size_bytes, size as u64);

        // Append trailing bytes directly to the stored local repository file.
        let blob_path = temp.path().join(&manifest.objects[0].content_key);
        {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&blob_path)
                .expect("open stored object blob");
            file.write_all(b"tail")
                .expect("append trailing bytes to stored object blob");
        }

        // Check via real hinted LocalBackupRepository, unhinted native-chunk (64 KiB)
        // stream over the real local file, and unhinted 8 KiB chunked stream.
        let unhinted_native = UnhintedChunkedLocalRepository::new(repository.clone(), None);
        let unhinted_8k = UnhintedChunkedLocalRepository::new(repository.clone(), Some(8_192));
        let repos: [(&str, &dyn BackupRepository); 3] = [
            ("local_hinted", &repository),
            ("local_unhinted_native_64k", &unhinted_native),
            ("local_unhinted_8k", &unhinted_8k),
        ];

        for (label, repo) in repos {
            let err = verify_manifest_and_objects(repo, &manifest)
                .await
                .expect_err(&format!(
                    "verify must reject trailing bytes (size={size}, mode={label})"
                ));
            assert!(
                matches!(err, BackupError::CapacityExceeded { limit_bytes } if limit_bytes == size as u64),
                "verify unexpected error (size={size}, mode={label}): {err:?}"
            );

            let live_temp = TempDir::new().expect("live object store");
            let live_store = Arc::new(LocalStorageBackend::new(live_temp.path()));
            let sink = BlobStoreRestoreObjectSink::new(
                Arc::clone(&live_store) as Arc<dyn BlobStore>,
                RestoreKeyScope::entire_store(),
            );
            let err = restore_objects(repo, &manifest, &sink)
                .await
                .expect_err(&format!(
                    "restore_objects preflight must reject trailing bytes (size={size}, mode={label})"
                ));
            assert!(
                matches!(err, BackupError::CapacityExceeded { limit_bytes } if limit_bytes == size as u64),
                "restore_objects preflight unexpected error (size={size}, mode={label}): {err:?}"
            );
            assert!(
                live_store
                    .list_blobs("")
                    .await
                    .expect("list live store")
                    .is_empty(),
                "failed restore_objects must not publish any blob (size={size}, mode={label})"
            );

            let target_db = MockDatabase::empty_restore_target();
            let err = restore_snapshot(
                repo,
                &target_db,
                manifest.snapshot_id,
                RestoreContext::empty_database(),
            )
            .await
            .expect_err(&format!(
                "restore_snapshot must reject trailing bytes (size={size}, mode={label})"
            ));
            assert!(
                matches!(
                    validation_source(err),
                    BackupError::CapacityExceeded { limit_bytes } if limit_bytes == size as u64
                ),
                "restore_snapshot unexpected error (size={size}, mode={label})"
            );
            assert!(target_db.restored_full().is_empty());

            let compacted_id = Uuid::new_v4();
            let err = compact_chain(
                repo,
                CompactChainRequest {
                    snapshot_id: compacted_id,
                    source_snapshot_id: manifest.snapshot_id,
                    created_at: 1_775_174_600,
                    app_id: "example-app".to_string(),
                    app_version: "0.1.0".to_string(),
                },
            )
            .await
            .expect_err(&format!(
                "compact_chain must reject trailing bytes (size={size}, mode={label})"
            ));
            assert!(
                matches!(err, BackupError::CapacityExceeded { limit_bytes } if limit_bytes == size as u64),
                "compact_chain unexpected error (size={size}, mode={label}): {err:?}"
            );
            assert!(
                !repository
                    .blob_exists(&snapshot_manifest_key(compacted_id))
                    .await
                    .expect("check compacted manifest absence"),
                "failed compaction must not leave a manifest (size={size}, mode={label})"
            );
            assert!(load_manifest(&repository, compacted_id).await.is_err());
        }
    }
}

#[tokio::test]
async fn trailing_bytes_on_restore_sink_read_rejected_before_forwarding_to_sink() {
    use graphql_orm_backup::{BlobStoreRestoreObjectSink, RestoreKeyScope};
    use graphql_orm_storage::{BlobStore, LocalStorageBackend};

    for (size, chunk_size) in [
        (0usize, 8_192usize),
        (8_000, 8_000),
        (8_000, 8_192),
        (8_192, 8_192),
        (65_536, 65_536),
    ] {
        let temp = TempDir::new().expect("owned repository");
        let original = pattern_bytes(size);
        let manifest = manifest_for_object_restore(
            &LocalBackupRepository::new(temp.path())
                .with_manifest_authenticator(enforcing_manifest_authenticator()),
            original.clone(),
        )
        .await;

        let authentic_chunks: Vec<Bytes> = if size == 0 {
            Vec::new()
        } else {
            original
                .chunks(chunk_size)
                .map(Bytes::copy_from_slice)
                .collect()
        };
        let mut tampered_chunks = authentic_chunks.clone();
        tampered_chunks.push(Bytes::from_static(b"tail"));
        tampered_chunks.push(Bytes::from_static(b"unread"));

        let expected_chunks_read = authentic_chunks.len() + authentic_chunks.len() + 1;
        let repository = VersionedObjectRepository {
            key: manifest.objects[0].content_key.clone(),
            preflight_chunks: authentic_chunks.clone(),
            restore_chunks: tampered_chunks,
            reads: AtomicUsize::new(0),
            chunks_read: Arc::default(),
            authenticator: enforcing_manifest_authenticator(),
            size_hint: None,
            lock: Mutex::default(),
        };
        let counting_sink = RecordingChunkSink::new();
        let err = restore_objects(&repository, &manifest, &counting_sink)
            .await
            .expect_err(&format!(
                "sink read must reject trailing bytes (size={size}, chunk_size={chunk_size})"
            ));
        assert!(
            matches!(err, BackupError::CapacityExceeded { limit_bytes } if limit_bytes == size as u64),
            "unexpected sink-read error (size={size}, chunk_size={chunk_size}): {err:?}"
        );
        assert_eq!(repository.reads.load(Ordering::SeqCst), 2);
        assert_eq!(
            repository.chunks_read.load(Ordering::SeqCst),
            expected_chunks_read,
            "trailing chunk must fail without polling further chunks (size={size}, chunk_size={chunk_size})"
        );
        assert!(
            counting_sink.forwarded_len() <= size,
            "sink must never receive bytes beyond recorded size (size={size}, forwarded={})",
            counting_sink.forwarded_len()
        );

        // Also test real local repository file mutated between preflight and sink read,
        // restoring into a real BlobStoreRestoreObjectSink.
        for rechunk in [None, Some(8_192)] {
            let local_temp = TempDir::new().expect("owned local repo");
            let local_repo = LocalBackupRepository::new(local_temp.path())
                .with_manifest_authenticator(enforcing_manifest_authenticator());
            let local_manifest = manifest_for_object_restore(&local_repo, original.clone()).await;
            let blob_path = local_temp
                .path()
                .join(&local_manifest.objects[0].content_key);
            let toctou_repo = UnhintedChunkedLocalRepository::new(local_repo, rechunk)
                .with_append_on_second_read(
                    local_manifest.objects[0].content_key.clone(),
                    blob_path,
                    b"tail".to_vec(),
                );
            let live_temp = TempDir::new().expect("live object store");
            let live_store = Arc::new(LocalStorageBackend::new(live_temp.path()));
            let sink = BlobStoreRestoreObjectSink::new(
                Arc::clone(&live_store) as Arc<dyn BlobStore>,
                RestoreKeyScope::entire_store(),
            );
            let err = restore_objects(&toctou_repo, &local_manifest, &sink)
                .await
                .expect_err(&format!(
                    "TOCTOU append on real local file must fail restore_objects (size={size}, rechunk={rechunk:?})"
                ));
            assert!(
                matches!(err, BackupError::CapacityExceeded { limit_bytes } if limit_bytes == size as u64),
                "unexpected TOCTOU error (size={size}, rechunk={rechunk:?}): {err:?}"
            );
            assert!(
                live_store
                    .list_blobs("")
                    .await
                    .expect("list live store")
                    .is_empty(),
                "failed TOCTOU restore must not publish blob (size={size}, rechunk={rechunk:?})"
            );
        }
    }
}

#[tokio::test]
async fn restore_metadata_validator_refuses_before_import_and_preserves_typed_source() {
    use std::collections::BTreeMap;
    use std::error::Error as _;

    use graphql_orm_backup::{
        BackupSnapshotConfig, CompactChainRequest, RestoreMetadataValidator, RestoreSnapshotConfig,
        compact_chain, create_full_backup_with_config, restore_snapshot_with_config,
    };

    #[derive(Debug)]
    struct TypedModuleRefusal(&'static str);

    impl std::fmt::Display for TypedModuleRefusal {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "newer module {}", self.0)
        }
    }

    impl std::error::Error for TypedModuleRefusal {}

    struct RejectNewerVersion {
        expected_version: &'static str,
    }

    impl RestoreMetadataValidator for RejectNewerVersion {
        fn validate_restore_metadata(
            &self,
            metadata: &BTreeMap<String, String>,
        ) -> Result<(), BackupError> {
            match metadata.get("com.example.module/version") {
                Some(version) if version != self.expected_version => {
                    Err(BackupError::restore_metadata_rejected_with_source(
                        "com.example.module/version",
                        "newer schema module version",
                        TypedModuleRefusal("0.86.0"),
                    ))
                }
                _ => Ok(()),
            }
        }
    }

    let temp = TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let source = MockDatabase::with_tables(vec![BackupTableExport {
        table_name: "items".to_string(),
        rows: vec![backup_row("items", "item-1", &[("name", "alpha")])],
    }]);
    let objects = MockObjectIndex::default();

    let created = create_full_backup_with_config(
        &repository,
        &source,
        &objects,
        backup_request(),
        &BackupSnapshotConfig::new().with_metadata_entry("com.example.module/version", "0.86.0"),
    )
    .await
    .expect("create full backup with metadata");
    assert_eq!(
        created
            .manifest
            .metadata
            .get("com.example.module/version")
            .map(String::as_str),
        Some("0.86.0")
    );

    // Compaction preserves manifest metadata on synthetic fulls.
    let compacted = compact_chain(
        &repository,
        CompactChainRequest {
            snapshot_id: Uuid::new_v4(),
            source_snapshot_id: created.manifest.snapshot_id,
            created_at: 1_775_174_500,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect("compact chain preserves metadata");
    assert_eq!(compacted.manifest.metadata, created.manifest.metadata);

    // Refused metadata fails in Validation before any restore_full call and keeps the typed cause.
    let refused_target = MockDatabase::empty_restore_target();
    let refused_config =
        RestoreSnapshotConfig::new().with_metadata_validator(Arc::new(RejectNewerVersion {
            expected_version: "0.85.0",
        }));
    let err = restore_snapshot_with_config(
        &repository,
        &refused_target,
        compacted.manifest.snapshot_id,
        RestoreContext::empty_database(),
        &refused_config,
    )
    .await
    .expect_err("newer metadata must be refused before import");
    assert!(err.is_restore_metadata_rejected());
    let source_err = validation_source(err);
    assert!(matches!(
        source_err,
        BackupError::RestoreMetadataRejected { .. }
    ));
    let typed = source_err
        .source()
        .and_then(|cause| cause.downcast_ref::<TypedModuleRefusal>())
        .expect("typed source must be preserved");
    assert_eq!(typed.0, "0.86.0");
    assert!(
        refused_target.restored_full().is_empty(),
        "refused restore must never call restore_full"
    );

    // Matching validator admits restore normally.
    let admitted_target = MockDatabase::empty_restore_target();
    let admitted_config =
        RestoreSnapshotConfig::new().with_metadata_validator(Arc::new(RejectNewerVersion {
            expected_version: "0.86.0",
        }));
    let restored = restore_snapshot_with_config(
        &repository,
        &admitted_target,
        compacted.manifest.snapshot_id,
        RestoreContext::empty_database(),
        &admitted_config,
    )
    .await
    .expect("matching metadata restores");
    assert_eq!(restored.full_row_count, 1);
    assert_eq!(admitted_target.restored_full().len(), 1);
}
