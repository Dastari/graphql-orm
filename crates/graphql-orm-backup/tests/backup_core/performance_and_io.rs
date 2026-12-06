//! Instrumented storage I/O counts and correctness regressions for issue #1033.

use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm_backup::{
    BACKUP_FORMAT_VERSION, BackupByteLimit, BackupCapacityLimits, BackupChangeAction,
    BackupChangeExport, BackupCompression, BackupError, BackupKind, BackupObjectIndex,
    BackupObjectRef, BackupRepository, BackupRow, BackupSnapshotManifest, BackupTableExport,
    BlobStoreRestoreObjectSink, CompactChainRequest, DatabaseBackupManifest, FullBackupRequest,
    GraphqlOrmBackupAdapter, GraphqlOrmBackupSchema, IncrementalBackupRequest, KeepPolicy,
    ManifestAuthenticator, ManifestKey, REPOSITORY_ID_KEY, RestoreContext, RestoreKeyScope,
    RestoreObjectVerification, RestoreOptions, RestoreSnapshotConfig, TableBackupEntry,
    authenticate_manifest, bytes_sha256_hex, compact_chain, compress_payload, create_full_backup,
    create_incremental_backup, database_changes_key, prune, restore_objects,
    restore_objects_with_options, restore_snapshot, restore_snapshot_with_config,
    snapshot_manifest_key, verify_manifest_and_objects, write_manifest,
};
use graphql_orm_storage::{
    BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
    StorageBackend, StorageByteStream, StorageError,
};
use serde_json::{Map, Value};
use uuid::Uuid;

#[derive(Default, Debug)]
struct RepoCounters {
    repo_id_gets: AtomicUsize,
    manifest_gets: AtomicUsize,
    db_payload_gets: AtomicUsize,
    object_gets: AtomicUsize,
    object_bytes_read: AtomicU64,
    object_put_attempts: AtomicUsize,
    object_bytes_uploaded: AtomicU64,
    object_blob_exists: AtomicUsize,
    list_snapshots_calls: AtomicUsize,
}

impl RepoCounters {
    fn reset(&self) {
        self.repo_id_gets.store(0, Ordering::SeqCst);
        self.manifest_gets.store(0, Ordering::SeqCst);
        self.db_payload_gets.store(0, Ordering::SeqCst);
        self.object_gets.store(0, Ordering::SeqCst);
        self.object_bytes_read.store(0, Ordering::SeqCst);
        self.object_put_attempts.store(0, Ordering::SeqCst);
        self.object_bytes_uploaded.store(0, Ordering::SeqCst);
        self.object_blob_exists.store(0, Ordering::SeqCst);
        self.list_snapshots_calls.store(0, Ordering::SeqCst);
    }
}

struct InstrumentedRepo {
    blobs: Mutex<BTreeMap<String, Bytes>>,
    authenticator: ManifestAuthenticator,
    limits: BackupCapacityLimits,
    counters: Arc<RepoCounters>,
}

impl InstrumentedRepo {
    fn new(authenticator: ManifestAuthenticator) -> Self {
        Self {
            blobs: Mutex::new(BTreeMap::new()),
            authenticator,
            limits: BackupCapacityLimits::default(),
            counters: Arc::new(RepoCounters::default()),
        }
    }

    fn with_limits(mut self, limits: BackupCapacityLimits) -> Self {
        self.limits = limits;
        self
    }

    fn set_raw_blob(&self, key: &str, body: Bytes) {
        self.blobs
            .lock()
            .expect("blobs")
            .insert(key.to_string(), body);
    }

    fn raw_blob(&self, key: &str) -> Option<Bytes> {
        self.blobs.lock().expect("blobs").get(key).cloned()
    }
}

#[async_trait]
impl BackupRepository for InstrumentedRepo {
    fn capacity_limits(&self) -> BackupCapacityLimits {
        self.limits
    }

    fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
        Some(&self.authenticator)
    }

    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        if key.starts_with("objects/") {
            self.counters
                .object_put_attempts
                .fetch_add(1, Ordering::SeqCst);
            self.counters
                .object_bytes_uploaded
                .fetch_add(body.len() as u64, Ordering::SeqCst);
        }
        self.blobs
            .lock()
            .expect("blobs")
            .insert(key.to_string(), body);
        Ok(())
    }

    async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
        if key.starts_with("objects/") {
            self.counters
                .object_put_attempts
                .fetch_add(1, Ordering::SeqCst);
            self.counters
                .object_bytes_uploaded
                .fetch_add(body.len() as u64, Ordering::SeqCst);
        }
        let mut blobs = self.blobs.lock().expect("blobs");
        if blobs.contains_key(key) {
            return Ok(false);
        }
        blobs.insert(key.to_string(), body);
        Ok(true)
    }

    async fn put_blob_stream_if_absent(
        &self,
        key: &str,
        body: StorageByteStream,
    ) -> Result<bool, BackupError> {
        // Real streaming backends (Local/SMB/S3) stream the whole body before
        // discovering the key already exists on publish.
        let bytes =
            graphql_orm_backup::collect_backup_stream(body, BackupByteLimit::Unbounded).await?;
        self.put_blob_if_absent(key, bytes).await
    }

    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        let bytes = self
            .blobs
            .lock()
            .expect("blobs")
            .get(key)
            .cloned()
            .ok_or_else(|| BackupError::MissingBlob {
                key: key.to_string(),
            })?;
        if key == REPOSITORY_ID_KEY {
            self.counters.repo_id_gets.fetch_add(1, Ordering::SeqCst);
        } else if key.ends_with("/manifest.json") {
            self.counters.manifest_gets.fetch_add(1, Ordering::SeqCst);
        } else if key.contains("/database/") {
            self.counters.db_payload_gets.fetch_add(1, Ordering::SeqCst);
        } else if key.starts_with("objects/") {
            self.counters.object_gets.fetch_add(1, Ordering::SeqCst);
            self.counters
                .object_bytes_read
                .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        }
        Ok(bytes)
    }

    async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
        let bytes = self.get_blob(key).await?;
        Ok(StorageByteStream::from_bytes(bytes))
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
        if key.starts_with("objects/") {
            self.counters
                .object_blob_exists
                .fetch_add(1, Ordering::SeqCst);
        }
        Ok(self.blobs.lock().expect("blobs").contains_key(key))
    }

    async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, BackupError> {
        if prefix == "snapshots" {
            self.counters
                .list_snapshots_calls
                .fetch_add(1, Ordering::SeqCst);
        }
        Ok(self
            .blobs
            .lock()
            .expect("blobs")
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }

    async fn delete_blob_once(&self, key: &str) -> Result<(), BackupError> {
        self.blobs.lock().expect("blobs").remove(key);
        Ok(())
    }

    async fn delete_blob(&self, key: &str) -> Result<(), BackupError> {
        self.blobs.lock().expect("blobs").remove(key);
        Ok(())
    }
}

struct InstrumentedObjectIndex {
    refs: Vec<BackupObjectRef>,
    bytes_by_key: HashMap<String, Bytes>,
    loads: AtomicUsize,
    bytes_read: AtomicU64,
}

impl InstrumentedObjectIndex {
    fn new(entries: Vec<(BackupObjectRef, Bytes)>) -> Self {
        let mut refs = Vec::with_capacity(entries.len());
        let mut bytes_by_key = HashMap::new();
        for (reference, bytes) in entries {
            bytes_by_key.insert(reference.storage_key.clone(), bytes);
            refs.push(reference);
        }
        Self {
            refs,
            bytes_by_key,
            loads: AtomicUsize::new(0),
            bytes_read: AtomicU64::new(0),
        }
    }
}

#[async_trait]
impl BackupObjectIndex for InstrumentedObjectIndex {
    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn graphql_orm_backup::FullExportObjectCollector>, BackupError> {
        Ok(Box::new(
            graphql_orm_backup::StaticFullExportObjectCollector::new(self.refs.clone()),
        ))
    }

    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(self.refs.clone())
    }

    async fn objects_from_incremental_export(
        &self,
        _: Uuid,
        _: &[BackupChangeExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(self.refs.clone())
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(self.refs.clone())
    }

    async fn load_object(&self, object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        let bytes = self
            .bytes_by_key
            .get(&object.storage_key)
            .cloned()
            .ok_or_else(|| BackupError::MissingBlob {
                key: object.storage_key.clone(),
            })?;
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.bytes_read
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        Ok(bytes)
    }

    async fn load_object_stream(
        &self,
        object: &BackupObjectRef,
    ) -> Result<StorageByteStream, BackupError> {
        Ok(StorageByteStream::from_bytes(
            self.load_object(object).await?,
        ))
    }
}

#[derive(Default)]
struct InstrumentedLiveStore {
    blobs: Mutex<BTreeMap<String, Bytes>>,
    blob_exists_calls: AtomicUsize,
    put_if_not_exists_calls: AtomicUsize,
    get_blob_calls: AtomicUsize,
}

#[async_trait]
impl BlobStore for InstrumentedLiveStore {
    fn backend(&self) -> StorageBackend {
        StorageBackend::Local
    }

    async fn put_blob(
        &self,
        key: &str,
        body: StorageByteStream,
        _: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        let bytes = graphql_orm_backup::collect_backup_stream(body, BackupByteLimit::Unbounded)
            .await
            .map_err(|err| StorageError::PreconditionFailed {
                key: key.to_string(),
                condition: err.to_string(),
            })?;
        let size = bytes.len() as u64;
        let sha = bytes_sha256_hex(&bytes);
        self.blobs
            .lock()
            .expect("blobs")
            .insert(key.to_string(), bytes);
        Ok(BlobWriteOutcome {
            size_bytes: size,
            sha256_hex: sha,
        })
    }

    async fn put_blob_if_not_exists(
        &self,
        key: &str,
        body: StorageByteStream,
        _: BlobPutOptions,
    ) -> Result<Option<BlobWriteOutcome>, StorageError> {
        self.put_if_not_exists_calls.fetch_add(1, Ordering::SeqCst);
        let bytes = graphql_orm_backup::collect_backup_stream(body, BackupByteLimit::Unbounded)
            .await
            .map_err(|err| StorageError::PreconditionFailed {
                key: key.to_string(),
                condition: err.to_string(),
            })?;
        let mut blobs = self.blobs.lock().expect("blobs");
        if blobs.contains_key(key) {
            return Ok(None);
        }
        let size = bytes.len() as u64;
        let sha = bytes_sha256_hex(&bytes);
        blobs.insert(key.to_string(), bytes);
        Ok(Some(BlobWriteOutcome {
            size_bytes: size,
            sha256_hex: sha,
        }))
    }

    async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
        self.get_blob_calls.fetch_add(1, Ordering::SeqCst);
        let bytes = self
            .blobs
            .lock()
            .expect("blobs")
            .get(key)
            .cloned()
            .ok_or_else(|| StorageError::MissingBlob {
                key: key.to_string(),
            })?;
        let size = bytes.len() as u64;
        Ok(BlobBody {
            key: key.to_string(),
            metadata: Some(BlobMetadata {
                key: key.to_string(),
                size_bytes: Some(size),
                sha256_hex: None,
                etag: None,
                last_modified: None,
            }),
            body: StorageByteStream::from_bytes(bytes),
        })
    }

    async fn blob_exists(&self, key: &str) -> Result<bool, StorageError> {
        self.blob_exists_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.blobs.lock().expect("blobs").contains_key(key))
    }

    async fn head_blob(&self, key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        Ok(self
            .blobs
            .lock()
            .expect("blobs")
            .get(key)
            .map(|b| BlobMetadata {
                key: key.to_string(),
                size_bytes: Some(b.len() as u64),
                sha256_hex: None,
                etag: None,
                last_modified: None,
            }))
    }

    async fn list_blobs_page(
        &self,
        prefix: &str,
        _: Option<String>,
        limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        let keys = self
            .blobs
            .lock()
            .expect("blobs")
            .keys()
            .filter(|k| k.starts_with(prefix))
            .take(limit)
            .cloned()
            .collect();
        Ok(BlobListPage {
            keys,
            next_continuation: None,
        })
    }

    async fn delete_blob(&self, key: &str) -> Result<(), StorageError> {
        self.blobs.lock().expect("blobs").remove(key);
        Ok(())
    }
}

#[derive(Default)]
struct MockDb {
    tables: Vec<BackupTableExport>,
    changes: Vec<BackupChangeExport>,
    restored_full: Mutex<Vec<BackupTableExport>>,
    restored_changes: Mutex<Vec<BackupChangeExport>>,
}

#[async_trait]
impl GraphqlOrmBackupAdapter for MockDb {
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
            migration_version: "20261204".to_string(),
            schema_hash: "schema-hash-1033".to_string(),
        })
    }

    async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
        Ok(self.restored_full.lock().expect("full").is_empty())
    }

    async fn export_full(
        &self,
        sink: &mut dyn graphql_orm_backup::BackupTableExportSink,
    ) -> Result<(), BackupError> {
        for table in &self.tables {
            sink.write_table(table.clone()).await?;
        }
        Ok(())
    }

    async fn export_incremental(&self, _: Uuid) -> Result<Vec<BackupChangeExport>, BackupError> {
        Ok(self.changes.clone())
    }

    async fn restore_full(
        &self,
        _: GraphqlOrmBackupSchema,
        source: &mut dyn graphql_orm_backup::BackupTableExportSource,
        _: RestoreContext,
    ) -> Result<(), BackupError> {
        let mut tables = Vec::new();
        for name in source.table_names() {
            if let Some(table) = source.take_table(&name).await? {
                tables.push(table);
            }
        }
        *self.restored_full.lock().expect("full") = tables;
        Ok(())
    }

    async fn restore_incremental(
        &self,
        changes: Vec<BackupChangeExport>,
        _: RestoreContext,
    ) -> Result<(), BackupError> {
        self.restored_changes
            .lock()
            .expect("changes")
            .extend(changes);
        Ok(())
    }
}

fn authenticator_with_size_limits() -> (ManifestAuthenticator, ManifestKey) {
    let key = ManifestKey::from_bytes(&[0x42; 32]).expect("key");
    let auth =
        ManifestAuthenticator::new(key.clone()).with_repository_identity(Uuid::from_u128(1033));
    (auth, key)
}

fn row(table: &str, pk: &str, val: &str) -> BackupRow {
    let mut values = Map::new();
    values.insert("name".to_string(), Value::String(val.to_string()));
    BackupRow {
        table_name: table.to_string(),
        primary_key: pk.to_string(),
        row_hash: bytes_sha256_hex(format!("{table}:{pk}:{val}").as_bytes()),
        values,
    }
}

fn make_object(id: u128, key: &str, bytes: Bytes) -> (BackupObjectRef, Bytes) {
    let reference = BackupObjectRef {
        object_id: Uuid::from_u128(id),
        storage_key: key.to_string(),
        sha256_hex: bytes_sha256_hex(&bytes),
        size_bytes: bytes.len() as u64,
        mime_type: Some("application/octet-stream".to_string()),
    };
    (reference, bytes)
}

#[tokio::test]
async fn deduplicated_backup_eliminates_redundant_uploads_and_source_reads() {
    let (auth, _) = authenticator_with_size_limits();
    let repo = InstrumentedRepo::new(auth);
    let blob_size = 64 * 1024;
    let payload_a = Bytes::from(vec![0xAA; blob_size]);
    let payload_b = Bytes::from(vec![0xBB; blob_size]);

    let db = MockDb {
        tables: vec![BackupTableExport {
            table_name: "items".to_string(),
            rows: vec![row("items", "1", "alpha")],
        }],
        ..MockDb::default()
    };

    // First backup writes payload_a once.
    let first_objects =
        InstrumentedObjectIndex::new(vec![make_object(1, "media/a.bin", payload_a.clone())]);
    create_full_backup(
        &repo,
        &db,
        &first_objects,
        FullBackupRequest {
            snapshot_id: Uuid::from_u128(100),
            created_at: 100,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("first backup");

    // Reset counters and back up again with:
    // - 1 already-existing object referenced 3 times (2 distinct live storage keys + 1 duplicate key)
    // - 1 brand-new object referenced 2 times (same live storage key)
    repo.counters.reset();
    let second_objects = InstrumentedObjectIndex::new(vec![
        make_object(1, "media/a.bin", payload_a.clone()),
        make_object(2, "media/a-copy.bin", payload_a.clone()),
        make_object(3, "media/a.bin", payload_a.clone()),
        make_object(4, "media/b.bin", payload_b.clone()),
        make_object(5, "media/b.bin", payload_b.clone()),
    ]);
    let second = create_full_backup(
        &repo,
        &db,
        &second_objects,
        FullBackupRequest {
            snapshot_id: Uuid::from_u128(101),
            created_at: 101,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("second backup");
    assert_eq!(second.manifest.objects.len(), 5);

    let puts = repo.counters.object_put_attempts.load(Ordering::SeqCst);
    let uploaded = repo.counters.object_bytes_uploaded.load(Ordering::SeqCst);
    let repo_gets = repo.counters.object_gets.load(Ordering::SeqCst);
    let repo_read = repo.counters.object_bytes_read.load(Ordering::SeqCst);
    let src_loads = second_objects.loads.load(Ordering::SeqCst);
    let src_read = second_objects.bytes_read.load(Ordering::SeqCst);
    let exists = repo.counters.object_blob_exists.load(Ordering::SeqCst);
    eprintln!(
        "[IO:dedup] exists={exists} puts={puts} uploaded={uploaded} repo_gets={repo_gets} repo_read={repo_read} src_loads={src_loads} src_read={src_read}"
    );

    // Payload A already exists: 0 uploads, 1 repo verify read, 2 distinct source reads.
    // Payload B is new: 1 upload, 0 repo verify reads, 1 source read.
    assert_eq!(puts, 1, "only new unique content_key should be uploaded");
    assert_eq!(uploaded, blob_size as u64);
    assert_eq!(repo_gets, 1, "existing unique content_key verified once");
    assert_eq!(repo_read, blob_size as u64);
    assert_eq!(
        src_loads, 3,
        "each distinct (storage_key, sha256) source read exactly once"
    );
    assert_eq!(src_read, (3 * blob_size) as u64);
}

async fn seed_chain_fixture() -> (InstrumentedRepo, BackupSnapshotManifest, Uuid, Bytes, Bytes) {
    let (auth, _) = authenticator_with_size_limits();
    let repo = InstrumentedRepo::new(auth);
    let payload_a = Bytes::from(vec![0x11; 4096]);
    let payload_b = Bytes::from(vec![0x22; 4096]);
    let payload_c = Bytes::from(vec![0x33; 4096]);

    let full_db = MockDb {
        tables: vec![
            BackupTableExport {
                table_name: "users".to_string(),
                rows: vec![row("users", "1", "Ada"), row("users", "2", "Grace")],
            },
            BackupTableExport {
                table_name: "notes".to_string(),
                rows: vec![row("notes", "10", "hello")],
            },
        ],
        ..MockDb::default()
    };
    let full_objects = InstrumentedObjectIndex::new(vec![
        make_object(1, "media/a1.bin", payload_a.clone()),
        make_object(2, "media/a2.bin", payload_a.clone()),
        make_object(3, "media/b1.bin", payload_b.clone()),
    ]);
    let full_id = Uuid::from_u128(200);
    let full = create_full_backup(
        &repo,
        &full_db,
        &full_objects,
        FullBackupRequest {
            snapshot_id: full_id,
            created_at: 200,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("full");

    let inc_db = MockDb {
        changes: vec![
            BackupChangeExport {
                table_name: "users".to_string(),
                primary_key: "2".to_string(),
                action: BackupChangeAction::Update,
                row: Some(row("users", "2", "Grace Hopper")),
                changed_at: 201,
            },
            BackupChangeExport {
                table_name: "users".to_string(),
                primary_key: "3".to_string(),
                action: BackupChangeAction::Create,
                row: Some(row("users", "3", "Linus")),
                changed_at: 201,
            },
        ],
        ..MockDb::default()
    };
    let inc_objects = InstrumentedObjectIndex::new(vec![
        make_object(4, "media/a3.bin", payload_a.clone()),
        make_object(5, "media/c1.bin", payload_c.clone()),
    ]);
    let inc_id = Uuid::from_u128(201);
    let _inc = create_incremental_backup(
        &repo,
        &inc_db,
        &inc_objects,
        IncrementalBackupRequest {
            snapshot_id: inc_id,
            parent_snapshot_id: full_id,
            created_at: 201,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("incremental");
    (repo, full.manifest, inc_id, payload_a, payload_b)
}

#[tokio::test]
async fn verify_deduplicates_duplicate_object_content_keys() {
    let (repo, full_manifest, _, _, _) = seed_chain_fixture().await;
    repo.counters.reset();
    verify_manifest_and_objects(&repo, &full_manifest)
        .await
        .expect("verify full");
    let verify_obj_gets = repo.counters.object_gets.load(Ordering::SeqCst);
    eprintln!("[IO:verify] object_gets={verify_obj_gets}");
    assert_eq!(verify_obj_gets, 2, "duplicate content_key verified once");
}

#[tokio::test]
async fn restore_snapshot_deduplicates_chain_object_verification_and_supports_skip_opt_in() {
    let (repo, _, inc_id, _, _) = seed_chain_fixture().await;
    repo.counters.reset();
    let target_db = MockDb::default();
    let restored = restore_snapshot(&repo, &target_db, inc_id, RestoreContext::empty_database())
        .await
        .expect("restore snapshot");
    assert_eq!(restored.manifest_chain_len, 2);
    assert_eq!(restored.full_row_count, 3);
    assert_eq!(restored.incremental_change_count, 2);
    let restore_obj_gets = repo.counters.object_gets.load(Ordering::SeqCst);
    let restore_db_gets = repo.counters.db_payload_gets.load(Ordering::SeqCst);
    let restore_id_gets = repo.counters.repo_id_gets.load(Ordering::SeqCst);
    eprintln!(
        "[IO:restore_snapshot:default] object_gets={restore_obj_gets} db_gets={restore_db_gets} repo_id_gets={restore_id_gets}"
    );
    assert_eq!(
        restore_obj_gets, 3,
        "default restore_snapshot verifies each unique chain object once (3 unique across 5 entries)"
    );
    assert_eq!(
        restore_db_gets, 6,
        "each DB payload verified in Validation preflight and again during Preparation decode"
    );
    assert_eq!(restore_id_gets, 1, "repository-id read once for chain");

    // Explicit opt-in skips object blob reads while still preflight-verifying
    // every database payload in the chain before any write.
    repo.counters.reset();
    let target_skip = MockDb::default();
    let config = RestoreSnapshotConfig::default()
        .with_object_verification(RestoreObjectVerification::SkipObjects);
    let restored_skip = restore_snapshot_with_config(
        &repo,
        &target_skip,
        inc_id,
        RestoreContext::empty_database(),
        &config,
    )
    .await
    .expect("restore snapshot with SkipObjects");
    assert_eq!(restored_skip, restored);
    let skip_obj_gets = repo.counters.object_gets.load(Ordering::SeqCst);
    let skip_db_gets = repo.counters.db_payload_gets.load(Ordering::SeqCst);
    let skip_id_gets = repo.counters.repo_id_gets.load(Ordering::SeqCst);
    eprintln!(
        "[IO:restore_snapshot:skip_objects] object_gets={skip_obj_gets} db_gets={skip_db_gets} repo_id_gets={skip_id_gets}"
    );
    assert_eq!(
        skip_obj_gets, 0,
        "SkipObjects opt-in does not download object blobs during restore_snapshot"
    );
    assert_eq!(skip_db_gets, 6);
    assert_eq!(skip_id_gets, 1);
}

#[tokio::test]
async fn restore_objects_skips_exists_probe_and_deduplicates_preflight() {
    let (repo, full_manifest, _, payload_a, payload_b) = seed_chain_fixture().await;
    repo.counters.reset();
    let live_store = Arc::new(InstrumentedLiveStore::default());
    let sink = BlobStoreRestoreObjectSink::new(
        Arc::clone(&live_store) as Arc<dyn BlobStore>,
        RestoreKeyScope::prefixes(["media"]).expect("scope"),
    );
    restore_objects(&repo, &full_manifest, &sink)
        .await
        .expect("restore objects");
    let sink_exists = live_store.blob_exists_calls.load(Ordering::SeqCst);
    let sink_puts = live_store.put_if_not_exists_calls.load(Ordering::SeqCst);
    let repo_obj_gets = repo.counters.object_gets.load(Ordering::SeqCst);
    eprintln!(
        "[IO:restore_objects] sink_blob_exists={sink_exists} sink_put_if_not_exists={sink_puts} repo_obj_gets={repo_obj_gets}"
    );
    assert_eq!(sink_exists, 0, "fresh object restore skips blob_exists RTT");
    assert_eq!(sink_puts, 3);
    // 2 unique content_keys preflighted + 3 sink writes = 5 reads (down from 6).
    assert_eq!(repo_obj_gets, 5);
    // Repeat restore stays idempotent!
    restore_objects(&repo, &full_manifest, &sink)
        .await
        .expect("idempotent repeat restore");
    assert_eq!(
        live_store.blobs.lock().expect("blobs").get("media/a1.bin"),
        Some(&payload_a)
    );
    assert_eq!(
        live_store.blobs.lock().expect("blobs").get("media/b1.bin"),
        Some(&payload_b)
    );
}

#[tokio::test]
async fn compact_chain_verifies_each_unique_object_and_payload_once() {
    let (repo, _, inc_id, _, _) = seed_chain_fixture().await;
    repo.counters.reset();
    let compact_id = Uuid::from_u128(202);
    let compacted = compact_chain(
        &repo,
        CompactChainRequest {
            snapshot_id: compact_id,
            source_snapshot_id: inc_id,
            created_at: 202,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("compact chain");
    let compact_obj_gets = repo.counters.object_gets.load(Ordering::SeqCst);
    let compact_db_gets = repo.counters.db_payload_gets.load(Ordering::SeqCst);
    let compact_id_gets = repo.counters.repo_id_gets.load(Ordering::SeqCst);
    eprintln!(
        "[IO:compact_chain] object_gets={compact_obj_gets} db_gets={compact_db_gets} repo_id_gets={compact_id_gets}"
    );
    assert_eq!(
        compact_obj_gets, 3,
        "3 unique objects across chain verified once"
    );
    assert_eq!(compact_db_gets, 3, "3 chain DB payloads read once");
    assert_eq!(compact_id_gets, 1, "repository-id checked once under lock");
    assert_eq!(compacted.manifest.database.row_count, 4);
    assert_eq!(compacted.manifest.objects.len(), 5);

    // Verify compacted snapshot restores byte-for-byte identically to the merged state.
    let compact_target = MockDb::default();
    restore_snapshot(
        &repo,
        &compact_target,
        compact_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect("restore compacted");
    let restored_users = compact_target
        .restored_full
        .lock()
        .expect("full")
        .iter()
        .find(|t| t.table_name == "users")
        .expect("users table")
        .rows
        .clone();
    assert_eq!(
        restored_users,
        vec![
            row("users", "1", "Ada"),
            row("users", "2", "Grace Hopper"),
            row("users", "3", "Linus"),
        ]
    );
}

#[tokio::test]
async fn prune_eliminates_redundant_manifest_reads_and_snapshot_listings() {
    let (repo, _, inc_id, _, _) = seed_chain_fixture().await;
    let compact_id = Uuid::from_u128(202);
    compact_chain(
        &repo,
        CompactChainRequest {
            snapshot_id: compact_id,
            source_snapshot_id: inc_id,
            created_at: 202,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("compact");
    let full_db = MockDb {
        tables: vec![BackupTableExport {
            table_name: "users".to_string(),
            rows: vec![row("users", "1", "Ada")],
        }],
        ..MockDb::default()
    };
    let full2_id = Uuid::from_u128(203);
    create_full_backup(
        &repo,
        &full_db,
        &InstrumentedObjectIndex::new(Vec::new()),
        FullBackupRequest {
            snapshot_id: full2_id,
            created_at: 203,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("full2");

    repo.counters.reset();
    let pruned = prune(
        &repo,
        &KeepPolicy {
            keep_last: 2,
            ..KeepPolicy::default()
        },
    )
    .await
    .expect("prune");
    assert_eq!(pruned.retained_snapshots, 2);
    assert_eq!(pruned.deleted_snapshots, 2);
    let prune_manifest_gets = repo.counters.manifest_gets.load(Ordering::SeqCst);
    let prune_id_gets = repo.counters.repo_id_gets.load(Ordering::SeqCst);
    let prune_lists = repo.counters.list_snapshots_calls.load(Ordering::SeqCst);
    eprintln!(
        "[IO:prune] manifest_gets={prune_manifest_gets} repo_id_gets={prune_id_gets} list_snapshots={prune_lists}"
    );
    assert_eq!(
        prune_manifest_gets, 4,
        "each manifest loaded once, not re-downloaded"
    );
    assert_eq!(prune_id_gets, 1, "repository-id loaded once for prune");
    assert_eq!(
        prune_lists, 3,
        "no extra snapshots listing for orphan sweep"
    );
}

#[tokio::test]
async fn compact_chain_ignores_create_or_update_change_without_row() {
    for action in [BackupChangeAction::Create, BackupChangeAction::Update] {
        let (auth, _) = authenticator_with_size_limits();
        let repo = InstrumentedRepo::new(auth.clone());
        let db = MockDb {
            tables: vec![BackupTableExport {
                table_name: "users".to_string(),
                rows: vec![row("users", "1", "Ada")],
            }],
            ..MockDb::default()
        };
        let full_id = Uuid::from_u128(300);
        create_full_backup(
            &repo,
            &db,
            &InstrumentedObjectIndex::new(Vec::new()),
            FullBackupRequest {
                snapshot_id: full_id,
                created_at: 300,
                app_id: "perf-app".to_string(),
                app_version: "1.0.0".to_string(),
            },
        )
        .await
        .expect("full");

        let inc_id = Uuid::from_u128(301);
        let rowless = BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "2".to_string(),
            action: action.clone(),
            row: None,
            changed_at: 301,
        };
        let mut raw_jsonl = serde_json::to_vec(&rowless).expect("serialize");
        raw_jsonl.push(b'\n');
        let compressed = compress_payload(&raw_jsonl).expect("compress");
        let change_key = database_changes_key(inc_id, "users");
        let change_sha = bytes_sha256_hex(&compressed);
        repo.put_blob(&change_key, Bytes::from(compressed))
            .await
            .expect("put change");

        let mut inc_manifest = BackupSnapshotManifest::builder(
            inc_id,
            BackupKind::Incremental,
            DatabaseBackupManifest {
                export_format: "jsonl".to_string(),
                compression: BackupCompression::Zstd,
                row_count: 1,
                table_count: 0,
                tables: Vec::new(),
                changes: vec![TableBackupEntry {
                    table_name: "users".to_string(),
                    row_count: 1,
                    content_key: change_key,
                    sha256_hex: change_sha,
                }],
            },
        )
        .format_version(BACKUP_FORMAT_VERSION)
        .parent_snapshot_id(Some(full_id))
        .created_at(301)
        .app_id("perf-app")
        .app_version("1.0.0")
        .graphql_orm_schema_version("20261204")
        .graphql_orm_schema_hash("schema-hash-1033")
        .database_backend("sqlite")
        .build();
        write_manifest(&repo, &mut inc_manifest)
            .await
            .expect("write inc manifest");

        let compact_id = Uuid::from_u128(302);
        let err = compact_chain(
            &repo,
            CompactChainRequest {
                snapshot_id: compact_id,
                source_snapshot_id: inc_id,
                created_at: 302,
                app_id: "perf-app".to_string(),
                app_version: "1.0.0".to_string(),
            },
        )
        .await
        .expect_err("row-less Create/Update change must fail closed during compaction");
        assert!(
            matches!(
                err,
                BackupError::MissingCompactionChangeRow {
                    snapshot_id,
                    ref table_name,
                    ref primary_key,
                    action: ref actual_action,
                } if snapshot_id == inc_id
                    && table_name == "users"
                    && primary_key == "2"
                    && *actual_action == action
            ),
            "expected MissingCompactionChangeRow for {action:?}, got {err:?}"
        );
        assert!(
            !repo
                .blob_exists(&snapshot_manifest_key(compact_id))
                .await
                .expect("exists"),
            "refused compaction must not seal a synthetic manifest"
        );
        assert!(
            repo.list_blobs(&format!("snapshots/{compact_id}/"))
                .await
                .expect("list")
                .is_empty(),
            "refused compaction must leave zero partial blobs"
        );
    }
}

#[tokio::test]
async fn restore_and_verify_preserve_corrupted_truncated_and_oversized_guards() {
    let (auth, _) = authenticator_with_size_limits();
    let repo = InstrumentedRepo::new(auth.clone()).with_limits(BackupCapacityLimits {
        object_bytes: BackupByteLimit::Bytes(1024),
        ..BackupCapacityLimits::default()
    });
    let payload = Bytes::from_static(b"authentic-object-bytes-1234567890");
    let db = MockDb {
        tables: vec![BackupTableExport {
            table_name: "items".to_string(),
            rows: vec![row("items", "1", "ok")],
        }],
        ..MockDb::default()
    };
    let objects =
        InstrumentedObjectIndex::new(vec![make_object(1, "media/obj.bin", payload.clone())]);
    let snap_id = Uuid::from_u128(400);
    let created = create_full_backup(
        &repo,
        &db,
        &objects,
        FullBackupRequest {
            snapshot_id: snap_id,
            created_at: 400,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("backup");
    let obj_key = created.manifest.objects[0].content_key.clone();
    let table_key = created.manifest.database.tables[0].content_key.clone();
    let orig_table = repo.raw_blob(&table_key).expect("table blob");

    // 1. Oversized object exceeding authenticated manifest size ceiling (#1068).
    let oversized = Bytes::from(vec![b'Z'; payload.len() + 64]);
    repo.set_raw_blob(&obj_key, oversized);
    let err = verify_manifest_and_objects(&repo, &created.manifest)
        .await
        .expect_err("oversized object refused by authenticated size bound");
    assert!(
        matches!(
            err,
            BackupError::CapacityExceeded { limit_bytes } if limit_bytes == payload.len() as u64
        ),
        "expected authenticated-manifest CapacityExceeded, got {err:?}"
    );
    let live_store = Arc::new(InstrumentedLiveStore::default());
    let sink = BlobStoreRestoreObjectSink::new(
        Arc::clone(&live_store) as Arc<dyn BlobStore>,
        RestoreKeyScope::entire_store(),
    );
    let err =
        restore_objects_with_options(&repo, &created.manifest, &sink, &RestoreOptions::default())
            .await
            .expect_err("oversized object refused on restore");
    assert!(
        matches!(
            err,
            BackupError::CapacityExceeded { limit_bytes } if limit_bytes == payload.len() as u64
        ),
        "expected authenticated-manifest CapacityExceeded on restore, got {err:?}"
    );
    assert!(live_store.blobs.lock().expect("blobs").is_empty());

    // 2. Truncated object refused on verify & restore.
    repo.set_raw_blob(&obj_key, payload.slice(..payload.len() / 2));
    assert!(matches!(
        verify_manifest_and_objects(&repo, &created.manifest).await,
        Err(BackupError::ChecksumMismatch { .. })
    ));
    assert!(matches!(
        restore_objects(&repo, &created.manifest, &sink).await,
        Err(BackupError::ChecksumMismatch { .. })
    ));

    // 3. Corrupted (same-length) object refused on verify & restore.
    let mut corrupted = payload.to_vec();
    corrupted[0] ^= 0xFF;
    repo.set_raw_blob(&obj_key, Bytes::from(corrupted));
    assert!(matches!(
        verify_manifest_and_objects(&repo, &created.manifest).await,
        Err(BackupError::ChecksumMismatch { .. })
    ));
    assert!(matches!(
        restore_objects(&repo, &created.manifest, &sink).await,
        Err(BackupError::ChecksumMismatch { .. })
    ));

    // Restore valid object; test corrupted & truncated DB payload.
    repo.set_raw_blob(&obj_key, payload.clone());
    repo.set_raw_blob(&table_key, orig_table.slice(..orig_table.len() - 1));
    let target = MockDb::default();
    let err = restore_snapshot(&repo, &target, snap_id, RestoreContext::empty_database())
        .await
        .expect_err("truncated table payload must fail restore");
    assert!(matches!(
        err,
        BackupError::RestoreStageFailed { ref source, .. }
            if matches!(**source, BackupError::ChecksumMismatch { .. })
    ));
    assert!(target.restored_full.lock().expect("full").is_empty());

    // Corrupted zstd with matching sealed manifest fails with Compression error.
    let garbage = Bytes::from_static(b"not-valid-zstd");
    let mut bad_zstd_manifest = created.manifest.clone();
    bad_zstd_manifest.snapshot_id = Uuid::from_u128(401);
    let bad_table_key = format!(
        "snapshots/{}/database/tables/items.jsonl.zst",
        bad_zstd_manifest.snapshot_id
    );
    bad_zstd_manifest.database.tables[0].content_key = bad_table_key.clone();
    bad_zstd_manifest.database.tables[0].sha256_hex = bytes_sha256_hex(&garbage);
    authenticate_manifest(&auth, &mut bad_zstd_manifest).expect("seal");
    repo.set_raw_blob(&bad_table_key, garbage);
    repo.set_raw_blob(
        &snapshot_manifest_key(bad_zstd_manifest.snapshot_id),
        Bytes::from(serde_json::to_vec(&bad_zstd_manifest).expect("json")),
    );
    let err = restore_snapshot(
        &repo,
        &target,
        bad_zstd_manifest.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("corrupted zstd must fail restore");
    assert!(matches!(
        err,
        BackupError::RestoreStageFailed { ref source, .. }
            if matches!(**source, BackupError::Compression { .. })
    ));
}

#[tokio::test]
async fn dedup_race_reuses_streamed_source_hash_without_second_source_read() {
    struct RacingRepo {
        inner: InstrumentedRepo,
        pretend_missing_once: AtomicUsize,
    }

    #[async_trait]
    impl BackupRepository for RacingRepo {
        fn capacity_limits(&self) -> BackupCapacityLimits {
            self.inner.capacity_limits()
        }
        fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
            self.inner.manifest_authenticator()
        }
        async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
            self.inner.put_blob(key, body).await
        }
        async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
            self.inner.put_blob_if_absent(key, body).await
        }
        async fn put_blob_stream_if_absent(
            &self,
            key: &str,
            body: StorageByteStream,
        ) -> Result<bool, BackupError> {
            self.inner.put_blob_stream_if_absent(key, body).await
        }
        async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
            self.inner.get_blob(key).await
        }
        async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
            self.inner.get_blob_stream(key).await
        }
        async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
            if key.starts_with("objects/")
                && self
                    .pretend_missing_once
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                    .is_ok()
            {
                return Ok(false);
            }
            self.inner.blob_exists(key).await
        }
        async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, BackupError> {
            self.inner.list_blobs(prefix).await
        }
        async fn delete_blob_once(&self, key: &str) -> Result<(), BackupError> {
            self.inner.delete_blob_once(key).await
        }
        async fn delete_blob(&self, key: &str) -> Result<(), BackupError> {
            self.inner.delete_blob(key).await
        }
    }

    let (auth, _) = authenticator_with_size_limits();
    let payload = Bytes::from(vec![0xCC; 16 * 1024]);
    let (obj_ref, _) = make_object(9, "media/raced.bin", payload.clone());
    let repo_inner = InstrumentedRepo::new(auth);
    repo_inner.set_raw_blob(
        &graphql_orm_backup::object_content_key(&obj_ref.sha256_hex),
        payload.clone(),
    );
    let repo = RacingRepo {
        inner: repo_inner,
        pretend_missing_once: AtomicUsize::new(1),
    };
    let objects = InstrumentedObjectIndex::new(vec![(obj_ref, payload)]);
    let db = MockDb::default();

    create_full_backup(
        &repo,
        &db,
        &objects,
        FullBackupRequest {
            snapshot_id: Uuid::from_u128(500),
            created_at: 500,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("race fallback succeeds");

    assert_eq!(
        objects.loads.load(Ordering::SeqCst),
        1,
        "when conditional upload consumed the stream to EOF and lost the race, source must not be read a second time"
    );
    assert_eq!(
        repo.inner.counters.object_gets.load(Ordering::SeqCst),
        1,
        "existing repository blob is still verified once"
    );
}

#[tokio::test]
async fn full_backup_and_restore_stream_one_table_at_a_time_and_reject_partial_consumption() {
    use graphql_orm_backup::{
        BackupTableExportSink, BackupTableExportSource, RestoreFailurePhase, database_table_key,
    };

    let (auth, _) = authenticator_with_size_limits();
    let repo = Arc::new(InstrumentedRepo::new(auth));
    let snapshot_id = Uuid::from_u128(600);

    // Custom streaming adapter that checks table 1 is already uploaded to the
    // repository BEFORE yielding table 2 during `export_full`, and during
    // `restore_full` checks table 2 is not fetched until after table 1 is consumed.
    struct StreamingOrderDb {
        repo: Arc<InstrumentedRepo>,
        snapshot_id: Uuid,
        skip_second_table_on_restore: bool,
        restored: Mutex<Vec<BackupTableExport>>,
    }

    #[async_trait]
    impl GraphqlOrmBackupAdapter for StreamingOrderDb {
        fn backup_metadata(&self) -> Result<BTreeMap<String, String>, BackupError> {
            Ok(BTreeMap::new())
        }

        fn validate_restore_metadata(
            &self,
            _metadata: &BTreeMap<String, String>,
        ) -> Result<(), BackupError> {
            Ok(())
        }

        async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
            Ok(GraphqlOrmBackupSchema {
                backend: "sqlite".to_string(),
                migration_version: "20261206".to_string(),
                schema_hash: "schema-streaming-1130".to_string(),
            })
        }

        async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
            Ok(true)
        }

        async fn export_full(
            &self,
            sink: &mut dyn BackupTableExportSink,
        ) -> Result<(), BackupError> {
            sink.write_table(BackupTableExport {
                table_name: "users".to_string(),
                rows: vec![row("users", "1", "Ada")],
            })
            .await?;
            // Table 1 must already be persisted in the repository before table 2 is exported.
            let users_key = database_table_key(self.snapshot_id, "users");
            assert!(
                self.repo.raw_blob(&users_key).is_some(),
                "create_full_backup must stream and upload table 1 before requesting table 2"
            );
            sink.write_table(BackupTableExport {
                table_name: "notes".to_string(),
                rows: vec![row("notes", "10", "hello")],
            })
            .await?;
            Ok(())
        }

        async fn export_incremental(
            &self,
            _: Uuid,
        ) -> Result<Vec<BackupChangeExport>, BackupError> {
            Ok(Vec::new())
        }

        async fn restore_full(
            &self,
            _: GraphqlOrmBackupSchema,
            source: &mut dyn BackupTableExportSource,
            _: RestoreContext,
        ) -> Result<(), BackupError> {
            let names = source.table_names();
            assert_eq!(names, vec!["users".to_string(), "notes".to_string()]);
            // Validation read both table blobs once (db_payload_gets == 2).
            let before_first = self.repo.counters.db_payload_gets.load(Ordering::SeqCst);
            let users = source
                .take_table("users")
                .await?
                .expect("users table present");
            let after_first = self.repo.counters.db_payload_gets.load(Ordering::SeqCst);
            assert_eq!(
                after_first - before_first,
                1,
                "taking table 1 must read only table 1's payload from repository"
            );
            self.restored.lock().expect("restored").push(users);
            if self.skip_second_table_on_restore {
                return Ok(());
            }
            let notes = source
                .take_table("notes")
                .await?
                .expect("notes table present");
            let after_second = self.repo.counters.db_payload_gets.load(Ordering::SeqCst);
            assert_eq!(
                after_second - after_first,
                1,
                "taking table 2 must read table 2's payload on demand"
            );
            self.restored.lock().expect("restored").push(notes);
            Ok(())
        }

        async fn restore_incremental(
            &self,
            _: Vec<BackupChangeExport>,
            _: RestoreContext,
        ) -> Result<(), BackupError> {
            Ok(())
        }
    }

    let db = StreamingOrderDb {
        repo: Arc::clone(&repo),
        snapshot_id,
        skip_second_table_on_restore: false,
        restored: Mutex::new(Vec::new()),
    };
    let objects = InstrumentedObjectIndex::new(Vec::new());
    create_full_backup(
        repo.as_ref(),
        &db,
        &objects,
        FullBackupRequest {
            snapshot_id,
            created_at: 600,
            app_id: "perf-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("streaming full backup");

    repo.counters.reset();
    let result = restore_snapshot(
        repo.as_ref(),
        &db,
        snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect("streaming restore");
    assert_eq!(result.full_table_count, 2);
    assert_eq!(result.full_row_count, 2);
    assert_eq!(db.restored.lock().expect("restored").len(), 2);

    // An adapter that returns Ok(()) without consuming every table fails closed.
    let partial_db = StreamingOrderDb {
        repo: Arc::clone(&repo),
        snapshot_id,
        skip_second_table_on_restore: true,
        restored: Mutex::new(Vec::new()),
    };
    repo.counters.reset();
    let err = restore_snapshot(
        repo.as_ref(),
        &partial_db,
        snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("incomplete consumption must fail closed");
    match err {
        BackupError::RestoreStageFailed { progress, source } => {
            assert_eq!(progress.phase, RestoreFailurePhase::Apply);
            assert!(
                source
                    .to_string()
                    .contains("without consuming all snapshot tables: notes"),
                "unexpected error: {source}"
            );
        }
        other => panic!("expected RestoreStageFailed(Apply), got {other:?}"),
    }
}
