//! Manifest authentication, snapshot identity and restore-target constraints.

#![cfg(not(windows))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm_backup::{
    BackupByteLimit, BackupChangeExport, BackupError, BackupObjectIndex, BackupObjectRef,
    BackupRepository, BackupRow, BackupSnapshotManifest, BackupTableExport,
    BlobStoreRestoreObjectSink, DeletedSnapshotLog, FullBackupRequest, GraphqlOrmBackupAdapter,
    GraphqlOrmBackupSchema, KeepPolicy, LEGACY_BACKUP_FORMAT_VERSION, LegacyManifestPolicy,
    LocalBackupRepository, ManifestAuthenticator, ManifestKey, RestoreContext, RestoreKeyScope,
    authenticate_manifest, bytes_sha256_hex, collect_backup_stream, compress_payload,
    create_full_backup, delete_snapshot_observed, load_manifest, prune, prune_observed,
    restore_objects, restore_snapshot, set_manifest_checksum, snapshot_manifest_key,
    verify_manifest_and_objects,
};
use graphql_orm_backup::{
    CompactChainRequest, IncrementalBackupRequest, RepositoryLockOptions, RestoreFailurePhase,
    compact_chain, create_incremental_backup, delete_snapshot,
};
use graphql_orm_storage::{BlobPutOptions, BlobStore, LocalStorageBackend, StorageByteStream};
use serde_json::{Map, Value};
use tempfile::TempDir;
use uuid::Uuid;

fn key(byte: u8) -> ManifestKey {
    ManifestKey::from_bytes(&[byte; 32]).expect("test key")
}

fn authenticator() -> ManifestAuthenticator {
    ManifestAuthenticator::new(key(7))
}

#[tokio::test]
async fn sealed_legacy_restore_accepts_copied_content_when_the_key_is_shared() {
    let source_dir = TempDir::new().unwrap();
    let target_dir = TempDir::new().unwrap();
    let source = repository(&source_dir);
    let target = repository(&target_dir);
    let mut old = backup_with_object(&source, "media/source.txt").await;
    seal_format_two(&mut old);
    write_raw_manifest(&source, &mut old).await;
    backup_with_object(&target, "media/target.txt").await;
    for prefix in ["snapshots", "objects"] {
        for key in source.list_blobs(prefix).await.unwrap() {
            target
                .put_blob(&key, source.get_blob(&key).await.unwrap())
                .await
                .unwrap();
        }
    }
    // This is an unavoidable legacy limitation, not repository-bound trust.
    // See docs/architecture.md#trust-model and MIGRATION.md step 4: use
    // TrustPinned when the sealing key has been shared across repositories.
    let accepting = legacy_repository(&target_dir, LegacyManifestPolicy::AcceptSealedLegacy);
    load_manifest(&accepting, old.snapshot_id).await.unwrap();
    verify_manifest_and_objects(&accepting, &old).await.unwrap();
    let database = MockDatabase::default();
    restore_snapshot(
        &accepting,
        &database,
        old.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .unwrap();
    assert_eq!(database.restored()[0].rows[0].values["name"], "Ada");
}

#[tokio::test]
async fn sealed_legacy_compaction_requires_every_legacy_input_to_be_pinned() {
    let dir = TempDir::new().unwrap();
    let repo = repository(&dir);
    let mut old = backup_with_object(&repo, "media/legacy.txt").await;
    seal_format_two(&mut old);
    write_raw_manifest(&repo, &mut old).await;
    let accepting = legacy_repository(&dir, LegacyManifestPolicy::AcceptSealedLegacy);
    let mut child = create_incremental_backup(
        &accepting,
        &MockDatabase::default(),
        &MockObjectIndex {
            object: entry_ref(&old.objects[0]),
            bytes: Bytes::from_static(b"object bytes"),
        },
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: old.snapshot_id,
            created_at: old.created_at + 1,
            app_id: old.app_id.clone(),
            app_version: old.app_version.clone(),
        },
    )
    .await
    .unwrap()
    .manifest;
    seal_format_two(&mut child);
    write_raw_manifest(&repo, &mut child).await;
    for policy in [
        LegacyManifestPolicy::AcceptSealedLegacy,
        LegacyManifestPolicy::TrustUnauthenticated,
        LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
            child.snapshot_id,
            child.checksum.clone(),
        )])),
    ] {
        let accepting = legacy_repository(&dir, policy);
        let before = accepting.list_blobs("").await.unwrap();
        let error = compact_chain(&accepting, compact_request(child.snapshot_id))
            .await
            .expect_err("unbound legacy data must not be resealed without a host checksum pin");
        assert!(
            matches!(error, BackupError::LegacyManifestRefused { snapshot_id } if snapshot_id == old.snapshot_id)
        );
        assert_eq!(
            accepting.list_blobs("").await.unwrap(),
            before,
            "no compaction writes and lock released"
        );
    }
    let pinned = legacy_repository(
        &dir,
        LegacyManifestPolicy::TrustPinned(BTreeMap::from([
            (old.snapshot_id, old.checksum.clone()),
            (child.snapshot_id, child.checksum.clone()),
        ])),
    );
    let compacted = compact_chain(&pinned, compact_request(child.snapshot_id))
        .await
        .unwrap();
    assert_eq!(compacted.manifest.format_version, 3);
    load_manifest(&repo, compacted.manifest.snapshot_id)
        .await
        .unwrap();
}

#[tokio::test]
async fn incremental_and_compaction_identity_mismatch_write_nothing_and_release_the_lock() {
    let dir = TempDir::new().unwrap();
    let repo = repository(&dir);
    let parent = backup_with_object(&repo, "media/parent.txt").await;
    let foreign_pin = WriteCountingRepository::new(
        LocalBackupRepository::new(dir.path())
            .with_manifest_authenticator(authenticator().with_repository_identity(Uuid::new_v4())),
    );
    let before = repo.list_blobs("").await.unwrap();
    let error = create_incremental_backup(
        &foreign_pin,
        &MockDatabase::default(),
        &MockObjectIndex {
            object: entry_ref(&parent.objects[0]),
            bytes: Bytes::from_static(b"object bytes"),
        },
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: parent.snapshot_id,
            created_at: parent.created_at + 1,
            app_id: parent.app_id.clone(),
            app_version: parent.app_version.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    assert!(
        !repo
            .blob_exists(graphql_orm_backup::REPOSITORY_LOCK_KEY)
            .await
            .unwrap()
    );
    assert_eq!(
        repo.list_blobs("").await.unwrap(),
        before,
        "incremental wrote nothing"
    );
    assert_eq!(
        foreign_pin
            .payload_writes
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no payload writes, including cleaned-up ones"
    );
    let error = compact_chain(&foreign_pin, compact_request(parent.snapshot_id))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    assert!(
        !repo
            .blob_exists(graphql_orm_backup::REPOSITORY_LOCK_KEY)
            .await
            .unwrap()
    );
    assert_eq!(
        repo.list_blobs("").await.unwrap(),
        before,
        "compaction wrote nothing"
    );
    assert_eq!(
        foreign_pin
            .payload_writes
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no payload writes, including cleaned-up ones"
    );
}

#[tokio::test]
async fn sealed_legacy_policy_refuses_unsealed_bad_and_downgraded_manifests() {
    let dir = TempDir::new().unwrap();
    let repo = repository(&dir);
    let modern = backup_with_object(&repo, "media/legacy.txt").await;
    let accepting = legacy_repository(&dir, LegacyManifestPolicy::AcceptSealedLegacy);
    let mut unsealed = legacy(&modern);
    write_raw_manifest(&repo, &mut unsealed).await;
    assert!(matches!(
        load_manifest(&accepting, modern.snapshot_id).await,
        Err(BackupError::LegacyManifestRefused { .. })
    ));
    let mut sealed = modern.clone();
    seal_format_two(&mut sealed);
    write_raw_manifest(&repo, &mut sealed).await;
    load_manifest(&accepting, modern.snapshot_id).await.unwrap();
    sealed.authentication.as_mut().unwrap().mac = "00".repeat(32);
    write_raw_manifest(&repo, &mut sealed).await;
    assert!(load_manifest(&accepting, modern.snapshot_id).await.is_err());
    for (format, remove_identity) in [(2, false), (2, true), (3, true)] {
        let mut downgraded = modern.clone();
        downgraded.format_version = format;
        if remove_identity {
            downgraded.authentication.as_mut().unwrap().repository_id = None;
        }
        write_raw_manifest(&repo, &mut downgraded).await;
        assert!(
            load_manifest(&accepting, modern.snapshot_id).await.is_err(),
            "relabelling a bound seal cannot turn it into an old seal"
        );
    }
}

#[tokio::test]
async fn sealed_legacy_policy_supports_restore_incremental_compaction_and_retention() {
    let dir = TempDir::new().unwrap();
    let repo = repository(&dir);
    let mut old = backup_with_object(&repo, "media/legacy.txt").await;
    seal_format_two(&mut old);
    write_raw_manifest(&repo, &mut old).await;
    repo.delete_blob(graphql_orm_backup::REPOSITORY_ID_KEY)
        .await
        .unwrap();
    let objects = MockObjectIndex {
        object: entry_ref(&old.objects[0]),
        bytes: Bytes::from_static(b"object bytes"),
    };
    let incremental = |parent_snapshot_id| IncrementalBackupRequest {
        snapshot_id: Uuid::new_v4(),
        parent_snapshot_id,
        created_at: old.created_at + 1,
        app_id: old.app_id.clone(),
        app_version: old.app_version.clone(),
    };
    assert!(prune(&repo, &KeepPolicy::default()).await.is_err());
    assert!(
        delete_snapshot(&repo, old.snapshot_id, &RepositoryLockOptions::default())
            .await
            .is_err()
    );
    assert!(
        create_incremental_backup(
            &repo,
            &MockDatabase::default(),
            &objects,
            incremental(old.snapshot_id)
        )
        .await
        .is_err()
    );
    let accepting = legacy_repository(&dir, LegacyManifestPolicy::AcceptSealedLegacy);
    verify_manifest_and_objects(&accepting, &old).await.unwrap();
    restore_snapshot(
        &accepting,
        &MockDatabase::default(),
        old.snapshot_id,
        RestoreContext::dry_run(),
    )
    .await
    .unwrap();
    let child = create_incremental_backup(
        &accepting,
        &MockDatabase::default(),
        &objects,
        incremental(old.snapshot_id),
    )
    .await
    .unwrap();
    restore_snapshot(
        &accepting,
        &MockDatabase::default(),
        child.manifest.snapshot_id,
        RestoreContext::dry_run(),
    )
    .await
    .unwrap();
    let pinned = legacy_repository(
        &dir,
        LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
            old.snapshot_id,
            old.checksum.clone(),
        )])),
    );
    let compacted = compact_chain(&pinned, compact_request(child.manifest.snapshot_id))
        .await
        .unwrap();
    assert_eq!(compacted.manifest.format_version, 3);
    prune(
        &accepting,
        &KeepPolicy {
            keep_last: 10,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    delete_snapshot(
        &accepting,
        child.manifest.snapshot_id,
        &RepositoryLockOptions::default(),
    )
    .await
    .unwrap();
    delete_snapshot(
        &accepting,
        old.snapshot_id,
        &RepositoryLockOptions::default(),
    )
    .await
    .unwrap();
    let strict = repository(&dir);
    load_manifest(&strict, compacted.manifest.snapshot_id)
        .await
        .unwrap();
    prune(&strict, &KeepPolicy::default()).await.unwrap();
}

#[tokio::test]
async fn incremental_chain_refuses_a_parent_copied_from_another_repository() {
    let source_dir = TempDir::new().unwrap();
    let source = repository(&source_dir);
    let parent = backup_with_object(&source, "media/parent.txt").await;
    let target_dir = TempDir::new().unwrap();
    let target = repository(&target_dir);
    graphql_orm_backup::initialize_repository_identity(&target)
        .await
        .unwrap();
    target
        .put_blob(
            &snapshot_manifest_key(parent.snapshot_id),
            source
                .get_blob(&snapshot_manifest_key(parent.snapshot_id))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let before = without_locks(target.list_blobs("").await.unwrap());
    let error = create_incremental_backup(
        &target,
        &MockDatabase::default(),
        &MockObjectIndex {
            object: entry_ref(&parent.objects[0]),
            bytes: Bytes::from_static(b"object bytes"),
        },
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: parent.snapshot_id,
            created_at: parent.created_at + 1,
            app_id: parent.app_id,
            app_version: parent.app_version,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    assert_eq!(without_locks(target.list_blobs("").await.unwrap()), before);
}

fn repository(temp: &TempDir) -> LocalBackupRepository {
    repository_with(temp, authenticator())
}

fn repository_with(temp: &TempDir, authenticator: ManifestAuthenticator) -> LocalBackupRepository {
    // The host fixture retains its pin independently of repository contents.
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    temp.path().hash(&mut hasher);
    let identity = Uuid::from_u128(u128::from(hasher.finish()));
    LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(authenticator.with_repository_identity(identity))
}

fn legacy_repository(temp: &TempDir, policy: LegacyManifestPolicy) -> LocalBackupRepository {
    repository_with(temp, authenticator().with_legacy_manifest_policy(policy))
}

fn restore_source(error: BackupError) -> BackupError {
    match error {
        BackupError::RestoreStageFailed { progress, source } => {
            assert!(!progress.target_may_have_changed());
            *source
        }
        other => other,
    }
}

#[tokio::test]
async fn tampered_manifest_with_recomputed_checksum_is_refused() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;

    // Replace the table payload and recompute every plain digest, as a writer
    // without the host key can.
    let forged_rows = serialize_rows(&[row("users", "99", "forged")]);
    let mut forged = manifest.clone();
    forged.database.tables[0].sha256_hex = bytes_sha256_hex(&forged_rows);
    forged.database.tables[0].row_count = 1;
    repository
        .put_blob(&forged.database.tables[0].content_key, forged_rows)
        .await
        .expect("overwrite payload");
    write_raw_manifest(&repository, &mut forged).await;

    let target = MockDatabase::default();
    let error = restore_snapshot(
        &repository,
        &target,
        manifest.snapshot_id,
        RestoreContext::dry_run(),
    )
    .await
    .expect_err("forged manifest must be refused");
    assert!(
        matches!(
            restore_source(error),
            BackupError::ManifestAuthenticationFailed { .. }
        ),
        "tampered contents fail the seal"
    );
    let error = restore_snapshot(
        &repository,
        &target,
        manifest.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("forged manifest must be refused");
    assert!(matches!(
        restore_source(error),
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    assert!(target.restored().is_empty(), "nothing may be applied");

    // The caller-supplied manifest path re-authenticates too.
    let sink = RecordingSink::default();
    let error = restore_objects(&repository, &forged, &sink)
        .await
        .expect_err("forged manifest refused for object restore");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    assert!(sink.restored().is_empty());
    verify_manifest_and_objects(&repository, &forged)
        .await
        .expect_err("verification refuses the forged manifest");
}

#[tokio::test]
async fn manifest_sealed_with_another_key_is_refused_and_rotation_is_explicit() {
    let temp = TempDir::new().expect("temp dir");
    let old = repository_with(&temp, ManifestAuthenticator::new(key(1)));
    let manifest = backup_with_object(&old, "media/a.txt").await;

    let rotated = repository_with(&temp, ManifestAuthenticator::new(key(2)));
    let error = load_manifest(&rotated, manifest.snapshot_id)
        .await
        .expect_err("unknown key refused");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));

    let rotated = repository_with(
        &temp,
        ManifestAuthenticator::new(key(2)).with_previous_key(key(1)),
    );
    load_manifest(&rotated, manifest.snapshot_id)
        .await
        .expect("previous key still verifies");
    let resealed = backup_with_object(&rotated, "media/b.txt").await;
    assert_eq!(
        resealed.authentication.expect("sealed").key_id,
        key(2).key_id(),
        "new manifests use the current key"
    );
}

#[tokio::test]
async fn repository_without_authenticator_fails_closed_before_writing() {
    let temp = TempDir::new().expect("temp dir");
    let sealed = repository(&temp);
    let manifest = backup_with_object(&sealed, "media/a.txt").await;
    let before = sealed.list_blobs("").await.expect("list");

    let unkeyed = WriteCountingRepository::new(LocalBackupRepository::new(temp.path()));
    let error = load_manifest(&unkeyed, manifest.snapshot_id)
        .await
        .expect_err("no authenticator");
    assert!(matches!(error, BackupError::ManifestAuthenticationRequired));
    let error = restore_snapshot(
        &unkeyed,
        &MockDatabase::default(),
        manifest.snapshot_id,
        RestoreContext::dry_run(),
    )
    .await
    .expect_err("no authenticator");
    assert!(matches!(
        restore_source(error),
        BackupError::ManifestAuthenticationRequired
    ));
    let error = try_backup(&unkeyed, "media/c.txt")
        .await
        .expect_err("backup refused without a key");
    assert!(matches!(error, BackupError::ManifestAuthenticationRequired));
    let error = prune(&unkeyed, &KeepPolicy::default())
        .await
        .expect_err("prune refused without a key");
    assert!(matches!(error, BackupError::ManifestAuthenticationRequired));
    let error = delete_snapshot(
        &unkeyed,
        manifest.snapshot_id,
        &RepositoryLockOptions::default(),
    )
    .await
    .expect_err("delete refused without a key");
    assert!(matches!(error, BackupError::ManifestAuthenticationRequired));
    let error = compact_chain(&unkeyed, compact_request(manifest.snapshot_id))
        .await
        .expect_err("compaction refused without a key");
    assert!(matches!(error, BackupError::ManifestAuthenticationRequired));
    let error = verify_manifest_and_objects(&unkeyed, &manifest)
        .await
        .expect_err("verification refused without a key");
    assert!(matches!(error, BackupError::ManifestAuthenticationRequired));
    assert_eq!(
        unkeyed.list_blobs("").await.expect("list"),
        before,
        "nothing written"
    );
    assert_eq!(
        unkeyed.writes.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no write, not even a lock blob"
    );
}

/// Counts mutation attempts and actual non-lock writes, including failed-run cleanup.
struct WriteCountingRepository {
    inner: LocalBackupRepository,
    writes: Arc<std::sync::atomic::AtomicUsize>,
    payload_writes: Arc<std::sync::atomic::AtomicUsize>,
}

impl WriteCountingRepository {
    fn new(inner: LocalBackupRepository) -> Self {
        Self {
            inner,
            writes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            payload_writes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
    fn wrote(&self, key: &str) {
        if key != graphql_orm_backup::REPOSITORY_LOCK_KEY {
            self.payload_writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl BackupRepository for WriteCountingRepository {
    fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
        self.inner.manifest_authenticator()
    }
    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wrote(key);
        self.inner.put_blob(key, body).await
    }
    async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let created = self.inner.put_blob_if_absent(key, body).await?;
        if created {
            self.wrote(key);
        }
        Ok(created)
    }
    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        self.inner.get_blob(key).await
    }
    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
        self.inner.blob_exists(key).await
    }
    async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, BackupError> {
        self.inner.list_blobs(prefix).await
    }
    async fn delete_blob_once(&self, key: &str) -> Result<(), BackupError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wrote(key);
        self.inner.delete_blob_once(key).await
    }
    async fn delete_blob(&self, key: &str) -> Result<(), BackupError> {
        self.writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.wrote(key);
        self.inner.delete_blob(key).await
    }
}

#[tokio::test]
async fn manifest_moved_to_another_snapshot_id_is_refused() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let other = Uuid::new_v4();
    let bytes = repository
        .get_blob(&snapshot_manifest_key(manifest.snapshot_id))
        .await
        .expect("manifest bytes");
    repository
        .put_blob(&snapshot_manifest_key(other), bytes)
        .await
        .expect("copy manifest");

    let error = load_manifest(&repository, other)
        .await
        .expect_err("manifest must match its path");
    assert!(matches!(
        error,
        BackupError::ManifestSnapshotMismatch { expected, actual, .. }
            if expected == other && actual == manifest.snapshot_id
    ));
    let error = restore_snapshot(
        &repository,
        &MockDatabase::default(),
        other,
        RestoreContext::dry_run(),
    )
    .await
    .expect_err("restore refuses the moved manifest");
    assert!(matches!(
        restore_source(error),
        BackupError::ManifestSnapshotMismatch { .. }
    ));
}

#[tokio::test]
async fn unknown_fields_and_unsupported_formats_are_refused() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let key = snapshot_manifest_key(manifest.snapshot_id);
    let original: Value =
        serde_json::from_slice(&repository.get_blob(&key).await.expect("manifest")).expect("json");

    let mut extra = original.clone();
    extra["unsealed_extension"] = Value::Bool(true);
    repository
        .put_blob(&key, Bytes::from(serde_json::to_vec(&extra).expect("json")))
        .await
        .expect("write");
    let error = load_manifest(&repository, manifest.snapshot_id)
        .await
        .expect_err("unknown field refused");
    assert!(matches!(error, BackupError::Serialization(_)));

    let mut future = manifest.clone();
    let future_version = graphql_orm_backup::BACKUP_FORMAT_VERSION + 1;
    future.format_version = future_version;
    future.authentication = None;
    write_raw_manifest(&repository, &mut future).await;
    let error = load_manifest(&repository, manifest.snapshot_id)
        .await
        .expect_err("unknown format refused");
    assert!(matches!(
        error,
        BackupError::UnsupportedManifestFormat { format_version, .. } if format_version == future_version
    ));

    // A current-format manifest with its seal stripped is refused even when
    // legacy manifests are trusted.
    let mut stripped = manifest.clone();
    stripped.authentication = None;
    write_raw_manifest(&repository, &mut stripped).await;
    let trusting = legacy_repository(&temp, LegacyManifestPolicy::TrustUnauthenticated);
    let error = load_manifest(&trusting, manifest.snapshot_id)
        .await
        .expect_err("unsealed current format refused");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
}

#[tokio::test]
async fn object_content_key_outside_its_namespace_is_refused() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;

    // Point the object at the table payload, with a matching digest, in a
    // legacy manifest that the host has chosen to trust.
    let mut forged = legacy(&manifest);
    forged.objects[0].content_key = forged.database.tables[0].content_key.clone();
    forged.objects[0].sha256_hex = forged.database.tables[0].sha256_hex.clone();
    write_raw_manifest(&repository, &mut forged).await;

    let trusting = legacy_repository(&temp, LegacyManifestPolicy::TrustUnauthenticated);
    let error = load_manifest(&trusting, manifest.snapshot_id)
        .await
        .expect_err("content key must stay in its namespace");
    assert!(matches!(error, BackupError::InvalidManifestEntry { .. }));

    let sink = RecordingSink::default();
    let error = restore_objects(&trusting, &forged, &sink)
        .await
        .expect_err("restore must refuse an out-of-namespace content key");
    assert!(matches!(error, BackupError::InvalidManifestEntry { .. }));
    assert!(sink.restored().is_empty());

    // The host never seals such a manifest either.
    let mut current = manifest.clone();
    current.objects[0].content_key = manifest.database.tables[0].content_key.clone();
    let error = authenticate_manifest(&authenticator(), &mut current)
        .expect_err("invalid entries are not sealed");
    assert!(matches!(error, BackupError::InvalidManifestEntry { .. }));
}

#[tokio::test]
async fn table_content_key_outside_its_snapshot_is_refused() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let other = backup_with_object(&repository, "media/b.txt").await;
    let trusting = legacy_repository(&temp, LegacyManifestPolicy::TrustUnauthenticated);

    for content_key in [
        "locks/../outside.jsonl.zst".to_string(),
        other.database.tables[0].content_key.clone(),
    ] {
        let mut forged = legacy(&manifest);
        forged.database.tables[0].content_key = content_key;
        write_raw_manifest(&repository, &mut forged).await;
        let error = load_manifest(&trusting, manifest.snapshot_id)
            .await
            .expect_err("table payload key must belong to its snapshot");
        assert!(matches!(error, BackupError::InvalidManifestEntry { .. }));
    }

    let mut forged = legacy(&manifest);
    forged.database.tables[0].table_name = "../users".to_string();
    write_raw_manifest(&repository, &mut forged).await;
    let error = load_manifest(&trusting, manifest.snapshot_id)
        .await
        .expect_err("table name must be one key segment");
    assert!(matches!(error, BackupError::InvalidManifestEntry { .. }));
}

#[tokio::test]
async fn restore_target_outside_the_allowed_keys_is_refused() {
    let temp = TempDir::new().expect("temp dir");
    let live_root = TempDir::new().expect("live store");
    let repository = repository(&temp);
    let live: Arc<dyn BlobStore> = Arc::new(LocalStorageBackend::new(live_root.path()));
    seed(&live, "config/settings.json", b"live").await;

    let manifest = backup_with_object(&repository, "config/settings.json").await;
    let sink = BlobStoreRestoreObjectSink::new(
        Arc::clone(&live),
        RestoreKeyScope::prefixes(["media"]).expect("scope"),
    );
    let error = restore_objects(&repository, &manifest, &sink)
        .await
        .expect_err("restore must not write outside the allowed namespace");
    assert!(matches!(
        error,
        BackupError::RestoreTargetRejected { storage_key, .. } if storage_key == "config/settings.json"
    ));
    assert_eq!(read(&live, "config/settings.json").await, "live");

    // A prefix matches whole segments only.
    let manifest = backup_with_object(&repository, "media-other/x").await;
    restore_objects(&repository, &manifest, &sink)
        .await
        .expect_err("sibling prefix is outside the scope");
    assert!(!live.blob_exists("media-other/x").await.expect("exists"));

    // Traversal is refused for every sink, before any object is restored.
    let mut forged = legacy(&backup_with_object(&repository, "media/a.txt").await);
    forged.objects[0].storage_key = "media/../config/settings.json".to_string();
    write_raw_manifest(&repository, &mut forged).await;
    let trusting = legacy_repository(&temp, LegacyManifestPolicy::TrustUnauthenticated);
    let recording = RecordingSink::default();
    let error = restore_objects(&trusting, &forged, &recording)
        .await
        .expect_err("traversal refused");
    assert!(matches!(error, BackupError::RestoreTargetRejected { .. }));
    assert!(recording.restored().is_empty());

    // Inside the scope, restore creates objects and never overwrites them.
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    restore_objects(&repository, &manifest, &sink)
        .await
        .expect("restore into scope");
    assert_eq!(read(&live, "media/a.txt").await, "object bytes");
    restore_objects(&repository, &manifest, &sink)
        .await
        .expect("identical content is left in place");
    seed(&live, "media/b.txt", b"different live bytes").await;
    let manifest = backup_with_object(&repository, "media/b.txt").await;
    let error = restore_objects(&repository, &manifest, &sink)
        .await
        .expect_err("different content is never overwritten");
    assert!(matches!(
        error,
        BackupError::RestoreObjectConflict { storage_key } if storage_key == "media/b.txt"
    ));
    assert_eq!(read(&live, "media/b.txt").await, "different live bytes");
}

#[tokio::test]
async fn backup_refuses_object_keys_restore_would_reject() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let error = try_backup(&repository, "../outside")
        .await
        .expect_err("invalid storage key refused at backup time");
    assert!(matches!(error, BackupError::RestoreTargetRejected { .. }));
    assert!(
        repository
            .list_blobs("snapshots")
            .await
            .expect("list")
            .is_empty()
    );
}

#[tokio::test]
async fn legacy_manifests_are_refused_unless_the_host_opts_in() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let sealed = backup_with_object(&repository, "media/a.txt").await;
    let mut legacy_manifest = legacy(&sealed);
    write_raw_manifest(&repository, &mut legacy_manifest).await;
    let snapshot_id = sealed.snapshot_id;
    let restore = |repository: LocalBackupRepository| async move {
        restore_snapshot(
            &repository,
            &MockDatabase::default(),
            snapshot_id,
            RestoreContext::dry_run(),
        )
        .await
        .map_err(restore_source)
    };

    // Default: refused.
    let error = restore(repository.clone())
        .await
        .expect_err("legacy refused by default");
    assert!(matches!(
        error,
        BackupError::LegacyManifestRefused { snapshot_id: id } if id == snapshot_id
    ));

    // An independently retained checksum authenticates historical format 1.
    let pinned = BTreeMap::from([(snapshot_id, legacy_manifest.checksum.clone())]);
    restore(legacy_repository(
        &temp,
        LegacyManifestPolicy::TrustPinned(pinned.clone()),
    ))
    .await
    .expect("host checksum pin authenticates format 1");
    for policy in [
        LegacyManifestPolicy::TrustPinned(BTreeMap::new()),
        LegacyManifestPolicy::AcceptSealedLegacy,
    ] {
        let error = restore(legacy_repository(&temp, policy))
            .await
            .expect_err("format 1 needs its own host-held checksum pin");
        assert!(matches!(error, BackupError::LegacyManifestRefused { .. }));
    }
    let mut altered = legacy_manifest.clone();
    altered.app_version = "altered".to_string();
    write_raw_manifest(&repository, &mut altered).await;
    let error = restore(legacy_repository(
        &temp,
        LegacyManifestPolicy::TrustPinned(pinned),
    ))
    .await
    .expect_err("altered legacy manifest no longer matches its pin");
    assert!(matches!(error, BackupError::LegacyManifestRefused { .. }));

    // Explicit trust: accepted, still subject to entry checks.
    restore(legacy_repository(
        &temp,
        LegacyManifestPolicy::TrustUnauthenticated,
    ))
    .await
    .expect("trusted legacy manifest restores");
}

#[tokio::test]
async fn legacy_manifest_written_by_earlier_releases_is_readable_when_trusted() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let sealed = backup_with_object(&repository, "media/a.txt").await;
    // Earlier releases serialized exactly these fields, with format version 1
    // and no seal.
    let mut fixture: Value = serde_json::to_value(&sealed).expect("json");
    let object = fixture.as_object_mut().expect("object");
    object.remove("authentication");
    object.insert("format_version".to_string(), Value::from(1));
    let mut parsed: BackupSnapshotManifest =
        serde_json::from_value(fixture.clone()).expect("legacy shape parses");
    set_manifest_checksum(&mut parsed).expect("checksum");
    fixture["checksum"] = Value::String(parsed.checksum.clone());
    repository
        .put_blob(
            &snapshot_manifest_key(sealed.snapshot_id),
            Bytes::from(serde_json::to_vec_pretty(&fixture).expect("json")),
        )
        .await
        .expect("write fixture");

    let trusting = legacy_repository(&temp, LegacyManifestPolicy::TrustUnauthenticated);
    let loaded = load_manifest(&trusting, sealed.snapshot_id)
        .await
        .expect("legacy manifest loads");
    assert_eq!(loaded.format_version, LEGACY_BACKUP_FORMAT_VERSION);
    assert!(loaded.authentication.is_none());
}

#[tokio::test]
async fn prune_refuses_a_forged_manifest_before_deleting_anything() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;

    // A forged "newest" snapshot would otherwise expire the real one.
    let mut forged = manifest.clone();
    forged.snapshot_id = Uuid::new_v4();
    forged.created_at += 1_000;
    forged.database.tables.clear();
    forged.objects.clear();
    write_raw_manifest(&repository, &mut forged).await;
    let before = repository.list_blobs("").await.expect("list");

    let error = prune(&repository, &KeepPolicy::default())
        .await
        .expect_err("forged manifest blocks pruning");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    let mut after = repository.list_blobs("").await.expect("list");
    after.retain(|key| !key.starts_with("locks/"));
    let mut before = before;
    before.retain(|key| !key.starts_with("locks/"));
    assert_eq!(after, before, "nothing deleted");
}

#[tokio::test]
async fn payload_swapped_after_verification_is_never_applied_or_compacted() {
    let temp = TempDir::new().expect("temp dir");
    let inner = repository(&temp);
    let manifest = backup_with_object(&inner, "media/a.txt").await;
    let table_key = manifest.database.tables[0].content_key.clone();
    let forged = serialize_rows(&[row("users", "99", "forged")]);

    // Genuine bytes on the first read (restore validation), forged bytes on decode.
    let swapping = SwappingRepository::new(inner.clone(), &table_key, forged.clone());
    let target = MockDatabase::default();
    let error = restore_snapshot(
        &swapping,
        &target,
        manifest.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("swapped payload refused");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("restore errors identify their stage");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert!(!progress.target_may_have_changed());
    assert!(matches!(
        *source,
        BackupError::ChecksumMismatch { ref key, .. } if *key == table_key
    ));
    assert!(target.restored().is_empty(), "forged rows never applied");
    assert_eq!(
        swapping.reads(),
        2,
        "restore validation read once and preparation read once"
    );

    let swapping = SwappingRepository::new(inner.clone(), &table_key, forged);
    verify_manifest_and_objects(&swapping, &manifest)
        .await
        .expect("verification passes on genuine first read");
    let request = compact_request(manifest.snapshot_id);
    let new_id = request.snapshot_id;
    let error = compact_chain(&swapping, request)
        .await
        .expect_err("swapped payload not compacted");
    assert!(matches!(
        error,
        BackupError::ChecksumMismatch { ref key, .. } if *key == table_key
    ));
    assert_eq!(
        swapping.reads(),
        2,
        "explicit verification read once and compaction read once"
    );
    assert!(
        !inner
            .blob_exists(&snapshot_manifest_key(new_id))
            .await
            .expect("exists"),
        "no synthetic full sealed over forged rows"
    );
}

/// Change payloads take the same digest-checked path as table payloads: an
/// incremental snapshot whose change payload is swapped after verification
/// is never applied or compacted (#612).
#[tokio::test]
async fn change_payload_swapped_after_verification_is_never_applied_or_compacted() {
    let temp = TempDir::new().expect("temp dir");
    let inner = repository(&temp);
    let full = backup_with_object(&inner, "media/a.txt").await;
    let change = |name: &str| BackupChangeExport {
        table_name: "users".to_string(),
        primary_key: "2".to_string(),
        action: graphql_orm_backup::BackupChangeAction::Create,
        row: Some(row("users", "2", name)),
        changed_at: 1_775_174_450,
    };
    let source = MockDatabase {
        changes: vec![change("Grace")],
        ..MockDatabase::default()
    };
    let incremental = create_incremental_backup(
        &inner,
        &source,
        &MockObjectIndex {
            object: entry_ref(&full.objects[0]),
            bytes: Bytes::from_static(b"object bytes"),
        },
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: full.snapshot_id,
            created_at: full.created_at + 1,
            app_id: full.app_id.clone(),
            app_version: full.app_version.clone(),
        },
    )
    .await
    .expect("incremental backup")
    .manifest;
    let change_key = incremental
        .database
        .changes
        .first()
        .expect("the incremental snapshot stores a change payload")
        .content_key
        .clone();

    // The genuine chain restores the change.
    let target = MockDatabase::default();
    restore_snapshot(
        &inner,
        &target,
        incremental.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect("genuine chain restores");
    assert_eq!(target.restored_changes().len(), 1);

    let mut forged = Vec::new();
    serde_json::to_writer(&mut forged, &change("forged")).expect("change json");
    forged.push(b'\n');
    let forged = Bytes::from(compress_payload(&forged).expect("compress"));

    // Genuine bytes on the first read (restore validation), forged bytes on decode.
    let swapping = SwappingRepository::new(inner.clone(), &change_key, forged.clone());
    let target = MockDatabase::default();
    let error = restore_snapshot(
        &swapping,
        &target,
        incremental.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("swapped change payload refused");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("restore errors identify their stage");
    };
    // Chain restore applies stage by stage: validation verified the genuine
    // chain, the full stage was applied, and the swapped change payload failed
    // during preparation before applying.
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert_eq!(progress.failed_manifest_id, Some(incremental.snapshot_id));
    assert_eq!(progress.completed_manifest_ids, [full.snapshot_id]);
    assert!(matches!(
        *source,
        BackupError::ChecksumMismatch { ref key, .. } if *key == change_key
    ));
    assert_eq!(target.restored()[0].rows[0].values["name"], "Ada");
    assert!(
        target.restored_changes().is_empty(),
        "forged change never applied"
    );
    assert_eq!(
        swapping.reads(),
        2,
        "restore validation read once and preparation read once"
    );

    let swapping = SwappingRepository::new(inner.clone(), &change_key, forged);
    verify_manifest_and_objects(&swapping, &incremental)
        .await
        .expect("verification passes on genuine first read");
    let request = compact_request(incremental.snapshot_id);
    let new_id = request.snapshot_id;
    let error = compact_chain(&swapping, request)
        .await
        .expect_err("swapped change payload not compacted");
    assert!(matches!(
        error,
        BackupError::ChecksumMismatch { ref key, .. } if *key == change_key
    ));
    assert_eq!(
        swapping.reads(),
        2,
        "explicit verification read once and compaction read once"
    );
    assert!(
        !inner
            .blob_exists(&snapshot_manifest_key(new_id))
            .await
            .expect("exists"),
        "no synthetic full sealed over a forged change"
    );
}

/// Reads at most `chunks` chunks of each object stream, then reports success
/// without reaching the end of the stream.
struct EarlyStopSink {
    chunks: usize,
    restored: Mutex<Vec<BackupObjectRef>>,
}

#[async_trait]
impl graphql_orm_backup::RestoreObjectSink for EarlyStopSink {
    async fn restore_object(
        &self,
        _object: BackupObjectRef,
        _bytes: Bytes,
    ) -> Result<(), BackupError> {
        unreachable!("the streaming method is overridden")
    }

    async fn restore_object_stream(
        &self,
        object: BackupObjectRef,
        stream: StorageByteStream,
    ) -> Result<(), BackupError> {
        use futures_util::StreamExt;
        let mut stream = stream.into_inner();
        for _ in 0..self.chunks {
            if stream.next().await.is_none() {
                break;
            }
        }
        self.restored.lock().expect("restored").push(object);
        Ok(())
    }
}

/// A sink that returns success before reading an object's stream to its end
/// never saw the digest check, so restore fails instead of reporting the
/// object restored (#612).
#[tokio::test]
async fn a_sink_that_stops_reading_early_fails_the_restore() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let object_key = manifest.objects[0].content_key.clone();
    for chunks in [0, 1] {
        let sink = EarlyStopSink {
            chunks,
            restored: Mutex::default(),
        };
        let error = restore_objects(&repository, &manifest, &sink)
            .await
            .expect_err("an unverified object must fail the restore");
        assert!(
            matches!(
                error,
                BackupError::ChecksumMismatch { ref key, ref actual, .. }
                    if *key == object_key && actual.starts_with("unverified")
            ),
            "{chunks} chunks: {error:?}"
        );
        assert_eq!(sink.restored.lock().expect("restored").len(), 1);
    }
}

#[tokio::test]
async fn object_swapped_after_verification_never_reaches_the_live_store() {
    let temp = TempDir::new().expect("temp dir");
    let live_root = TempDir::new().expect("live store");
    let inner = repository(&temp);
    let manifest = backup_with_object(&inner, "media/a.txt").await;
    let object_key = manifest.objects[0].content_key.clone();
    let swapping = SwappingRepository::new(
        inner.clone(),
        &object_key,
        Bytes::from_static(b"forged bytes"),
    );

    let live: Arc<dyn BlobStore> = Arc::new(LocalStorageBackend::new(live_root.path()));
    let sink = BlobStoreRestoreObjectSink::new(
        Arc::clone(&live),
        RestoreKeyScope::prefixes(["media"]).expect("scope"),
    );
    let error = restore_objects(&swapping, &manifest, &sink)
        .await
        .expect_err("swapped object refused");
    assert!(matches!(
        error,
        BackupError::ChecksumMismatch { ref key, .. } if *key == object_key
    ));
    assert!(
        !live.blob_exists("media/a.txt").await.expect("exists"),
        "conditional create aborted before commit"
    );
    assert!(
        walk(live_root.path()).is_empty(),
        "no temporary or partial file remains"
    );

    // A longer swap on read 2 is refused even earlier by the default format-3
    // manifest object-size bound before the sink sees any bytes.
    let longer_swapping = SwappingRepository::new(
        inner.clone(),
        &object_key,
        Bytes::from_static(b"forged object"),
    );
    let error = restore_objects(&longer_swapping, &manifest, &sink)
        .await
        .expect_err("longer swapped object refused by manifest size bound");
    assert!(matches!(
        error,
        BackupError::CapacityExceeded { limit_bytes: 12 }
    ));
    assert!(
        walk(live_root.path()).is_empty(),
        "no temporary or partial file remains after size refusal"
    );

    // A buffering sink never receives the forged bytes either.
    let swapping = SwappingRepository::new(inner, &object_key, Bytes::from_static(b"forged"));
    let recording = RecordingSink::default();
    restore_objects(&swapping, &manifest, &recording)
        .await
        .expect_err("swapped object refused");
    assert!(recording.restored().is_empty());
}

#[tokio::test]
async fn forged_manifests_are_refused_by_compaction_and_deletion() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let mut forged = manifest.clone();
    forged.app_version = "forged".to_string();
    write_raw_manifest(&repository, &mut forged).await;
    let before = without_locks(repository.list_blobs("").await.expect("list"));

    verify_manifest_and_objects(&repository, &forged)
        .await
        .expect_err("verification refuses a forged manifest");
    let request = compact_request(manifest.snapshot_id);
    let error = compact_chain(&repository, request)
        .await
        .expect_err("compaction refuses a forged source");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    let error = delete_snapshot(
        &repository,
        manifest.snapshot_id,
        &RepositoryLockOptions::default(),
    )
    .await
    .expect_err("deletion refuses a forged manifest");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { .. }
    ));
    assert_eq!(
        without_locks(repository.list_blobs("").await.expect("list")),
        before,
        "nothing written or deleted"
    );
}

#[tokio::test]
async fn forged_or_unsealed_parent_breaks_an_incremental_chain() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let full = backup_with_object(&repository, "media/a.txt").await;
    let incremental_id = Uuid::new_v4();
    create_incremental_backup(
        &repository,
        &MockDatabase::default(),
        &MockObjectIndex {
            object: full.objects.first().map(entry_ref).expect("object"),
            bytes: Bytes::from_static(b"object bytes"),
        },
        IncrementalBackupRequest {
            snapshot_id: incremental_id,
            parent_snapshot_id: full.snapshot_id,
            created_at: 1_775_174_500,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect("incremental backup");
    let restore = || {
        let repository = repository.clone();
        async move {
            restore_snapshot(
                &repository,
                &MockDatabase::default(),
                incremental_id,
                RestoreContext::dry_run(),
            )
            .await
            .map_err(restore_source)
        }
    };
    restore().await.expect("sealed chain restores");

    let mut forged = full.clone();
    forged.created_at += 1;
    write_raw_manifest(&repository, &mut forged).await;
    let error = restore().await.expect_err("forged parent refused");
    assert!(matches!(
        error,
        BackupError::ManifestAuthenticationFailed { ref key, .. }
            if *key == snapshot_manifest_key(full.snapshot_id)
    ));

    let mut unsealed = legacy(&full);
    write_raw_manifest(&repository, &mut unsealed).await;
    let error = restore().await.expect_err("unsealed parent refused");
    assert!(matches!(
        error,
        BackupError::LegacyManifestRefused { snapshot_id } if snapshot_id == full.snapshot_id
    ));
}

#[tokio::test]
async fn compaction_refuses_an_existing_snapshot_id() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let first = backup_with_object(&repository, "media/a.txt").await;
    let second = backup_with_object(&repository, "media/b.txt").await;
    let manifest_key = snapshot_manifest_key(second.snapshot_id);
    let before = repository.get_blob(&manifest_key).await.expect("manifest");

    let mut request = compact_request(first.snapshot_id);
    request.snapshot_id = second.snapshot_id;
    let error = compact_chain(&repository, request)
        .await
        .expect_err("existing snapshot id refused");
    assert!(matches!(
        error,
        BackupError::SnapshotExists { snapshot_id } if snapshot_id == second.snapshot_id
    ));
    assert_eq!(
        repository.get_blob(&manifest_key).await.expect("manifest"),
        before,
        "existing snapshot unchanged"
    );
}

fn compact_request(source_snapshot_id: Uuid) -> CompactChainRequest {
    CompactChainRequest {
        snapshot_id: Uuid::new_v4(),
        source_snapshot_id,
        created_at: 1_775_174_900,
        app_id: "example-app".to_string(),
        app_version: "0.1.0".to_string(),
    }
}

fn entry_ref(entry: &graphql_orm_backup::ObjectBackupEntry) -> BackupObjectRef {
    BackupObjectRef {
        object_id: entry.object_id,
        storage_key: entry.storage_key.clone(),
        sha256_hex: entry.sha256_hex.clone(),
        size_bytes: entry.size_bytes,
        mime_type: entry.mime_type.clone(),
    }
}

fn without_locks(mut keys: Vec<String>) -> Vec<String> {
    keys.retain(|key| !key.starts_with("locks/"));
    keys
}

fn walk(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

/// Serves genuine bytes for one key on its first read and `forged` bytes on
/// every later read, as a repository writer or endpoint could.
#[derive(Clone)]
struct SwappingRepository {
    inner: LocalBackupRepository,
    key: String,
    forged: Bytes,
    reads: Arc<std::sync::atomic::AtomicUsize>,
}

impl SwappingRepository {
    fn new(inner: LocalBackupRepository, key: &str, forged: Bytes) -> Self {
        Self {
            inner,
            key: key.to_string(),
            forged,
            reads: Arc::default(),
        }
    }

    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl BackupRepository for SwappingRepository {
    fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
        self.inner.manifest_authenticator()
    }
    async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
        if key == self.key && self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0 {
            return Ok(StorageByteStream::from_bytes(self.forged.clone()));
        }
        self.inner.get_blob_stream(key).await
    }
    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        collect_backup_stream(self.get_blob_stream(key).await?, BackupByteLimit::Unbounded).await
    }
    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        self.inner.put_blob(key, body).await
    }
    async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
        self.inner.put_blob_if_absent(key, body).await
    }
    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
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

/// Downgrades a sealed manifest to the legacy unauthenticated format.
fn legacy(manifest: &BackupSnapshotManifest) -> BackupSnapshotManifest {
    let mut legacy = manifest.clone();
    legacy.format_version = LEGACY_BACKUP_FORMAT_VERSION;
    legacy.authentication = None;
    legacy
}

async fn seed(store: &Arc<dyn BlobStore>, key: &str, bytes: &'static [u8]) {
    store
        .put_blob(
            key,
            StorageByteStream::from_bytes(Bytes::from_static(bytes)),
            BlobPutOptions::default(),
        )
        .await
        .expect("seed live key");
}

async fn read(store: &Arc<dyn BlobStore>, key: &str) -> String {
    let body = store.get_blob(key).await.expect("live key").body;
    let bytes = collect_backup_stream(body, BackupByteLimit::Unbounded)
        .await
        .expect("read live key");
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

async fn backup_with_object(
    repository: &LocalBackupRepository,
    storage_key: &str,
) -> BackupSnapshotManifest {
    try_backup(repository, storage_key)
        .await
        .expect("create full backup")
}

async fn try_backup(
    repository: &dyn BackupRepository,
    storage_key: &str,
) -> Result<BackupSnapshotManifest, BackupError> {
    try_backup_as(repository, storage_key, Uuid::new_v4(), 1_775_174_400).await
}

async fn try_backup_as(
    repository: &dyn BackupRepository,
    storage_key: &str,
    snapshot_id: Uuid,
    created_at: i64,
) -> Result<BackupSnapshotManifest, BackupError> {
    let bytes = Bytes::from_static(b"object bytes");
    let objects = MockObjectIndex {
        object: BackupObjectRef {
            object_id: Uuid::new_v4(),
            storage_key: storage_key.to_string(),
            sha256_hex: bytes_sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
            mime_type: None,
        },
        bytes,
    };
    let database = MockDatabase {
        tables: vec![BackupTableExport {
            table_name: "users".to_string(),
            rows: vec![row("users", "1", "Ada")],
        }],
        ..MockDatabase::default()
    };
    create_full_backup(
        repository,
        &database,
        &objects,
        FullBackupRequest {
            snapshot_id,
            created_at,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .map(|result| result.manifest)
}

/// Every snapshot and object blob, as a repository writer can copy them.
async fn copy_out(repository: &LocalBackupRepository) -> Vec<(String, Bytes)> {
    let mut blobs = Vec::new();
    for prefix in ["snapshots", "objects"] {
        for key in repository.list_blobs(prefix).await.expect("list") {
            let bytes = repository.get_blob(&key).await.expect("read");
            blobs.push((key, bytes));
        }
    }
    blobs
}

/// Two full snapshots, the older of which is pruned and then put back with
/// every one of its blobs, as anyone with repository write access can do.
/// Returns the ids of the retained and of the pruned-and-replayed snapshot.
async fn prune_then_replay(temp: &TempDir) -> (Uuid, Uuid) {
    let repository = repository(temp);
    let old = try_backup_as(&repository, "media/old.txt", Uuid::new_v4(), 1_775_174_400)
        .await
        .expect("old backup");
    let kept = try_backup_as(&repository, "media/kept.txt", Uuid::new_v4(), 1_775_174_500)
        .await
        .expect("kept backup");
    let copied = copy_out(&repository).await;

    let deleted = DeletedSnapshotLog::new();
    let pruned = prune_observed(&repository, &KeepPolicy::default(), &deleted)
        .await
        .expect("prune");
    assert_eq!(deleted.snapshot_ids(), vec![old.snapshot_id]);
    assert_eq!(pruned.deleted_snapshot_ids, vec![old.snapshot_id]);
    assert_eq!(pruned.deleted_snapshots, 1);
    assert!(load_manifest(&repository, old.snapshot_id).await.is_err());

    for (key, bytes) in copied {
        if !repository.blob_exists(&key).await.expect("exists") {
            repository.put_blob(&key, bytes).await.expect("replay");
        }
    }
    // The seal is the host's own, so without a host record it verifies again.
    load_manifest(&repository, old.snapshot_id)
        .await
        .expect("a sealed manifest alone cannot tell that it was deleted");
    (kept.snapshot_id, old.snapshot_id)
}

fn not_admitted(error: &BackupError, snapshot_id: Uuid) -> bool {
    error.is_snapshot_not_admitted()
        && matches!(error, BackupError::SnapshotNotAdmitted { snapshot_id: refused, .. } if *refused == snapshot_id)
}

#[tokio::test]
async fn a_pruned_snapshot_put_back_is_refused_by_the_revocation_record() {
    let temp = TempDir::new().expect("temp dir");
    let (kept, replayed) = prune_then_replay(&temp).await;
    let repository = repository_with(&temp, authenticator().with_revoked_snapshots([replayed]));

    let error = load_manifest(&repository, replayed)
        .await
        .expect_err("revoked snapshot is refused");
    assert!(not_admitted(&error, replayed), "{error}");
    let error = restore_snapshot(
        &repository,
        &MockDatabase::default(),
        replayed,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("a revoked snapshot is never restored");
    assert!(error.is_snapshot_not_admitted(), "{error}");
    assert!(not_admitted(&restore_source(error), replayed));
    load_manifest(&repository, kept)
        .await
        .expect("the retained snapshot is unaffected");

    // Retention never runs over a snapshot the host did not admit.
    let before = without_locks(repository.list_blobs("").await.expect("list"));
    let error = prune(&repository, &KeepPolicy::default())
        .await
        .expect_err("prune refuses while a revoked snapshot is listed");
    assert!(not_admitted(&error, replayed), "{error}");
    assert_eq!(
        without_locks(repository.list_blobs("").await.expect("list")),
        before,
        "nothing deleted"
    );

    // Deleting it by id removes it without trusting its manifest.
    let log = DeletedSnapshotLog::new();
    let deleted = delete_snapshot_observed(
        &repository,
        replayed,
        &RepositoryLockOptions::default(),
        &log,
    )
    .await
    .expect("delete the replayed snapshot");
    assert_eq!(log.snapshot_ids(), vec![replayed]);
    assert_eq!(deleted.deleted_snapshot_ids, vec![replayed]);
    assert_eq!(deleted.retained_snapshots, 1);
    assert!(
        repository
            .list_blobs(&format!("snapshots/{replayed}"))
            .await
            .expect("list")
            .is_empty()
    );
    let pruned = prune(&repository, &KeepPolicy::default())
        .await
        .expect("prune runs again");
    assert_eq!(pruned.retained_snapshots, 1);
    assert_eq!(pruned.deleted_snapshots, 0);
    load_manifest(&repository, kept).await.expect("still there");
}

#[tokio::test]
async fn a_revoked_snapshot_id_is_never_sealed_again() {
    let temp = TempDir::new().expect("temp dir");
    let revoked = Uuid::new_v4();
    let repository = repository_with(&temp, authenticator().with_revoked_snapshots([revoked]));
    try_backup(&repository, "media/first.txt")
        .await
        .expect("other ids are unaffected");
    let before = without_locks(repository.list_blobs("").await.expect("list"));
    let error = try_backup_as(&repository, "media/again.txt", revoked, 1_775_174_600)
        .await
        .expect_err("a revoked id is not written");
    assert!(not_admitted(&error, revoked), "{error}");
    assert_eq!(
        without_locks(repository.list_blobs("snapshots").await.expect("list")),
        before
            .into_iter()
            .filter(|key| key.starts_with("snapshots/"))
            .collect::<Vec<_>>(),
        "no manifest or payload of the revoked id remains"
    );
}

#[tokio::test]
async fn a_known_snapshot_record_admits_only_listed_snapshots() {
    let temp = TempDir::new().expect("temp dir");
    let (kept, replayed) = prune_then_replay(&temp).await;
    let repository = repository_with(&temp, authenticator().with_known_snapshots([kept]));

    load_manifest(&repository, kept)
        .await
        .expect("listed snapshot");
    let error = load_manifest(&repository, replayed)
        .await
        .expect_err("unlisted snapshot is refused");
    assert!(not_admitted(&error, replayed), "{error}");

    // A new snapshot is written without being listed, and read once the host
    // has recorded it.
    let added = try_backup(&repository, "media/new.txt")
        .await
        .expect("writing does not need the id on the list");
    let error = load_manifest(&repository, added.snapshot_id)
        .await
        .expect_err("not yet recorded");
    assert!(not_admitted(&error, added.snapshot_id), "{error}");
    let recorded = repository_with(
        &temp,
        authenticator().with_known_snapshots([kept, added.snapshot_id]),
    );
    load_manifest(&recorded, added.snapshot_id)
        .await
        .expect("recorded snapshot");
    // Both records apply together: revocation wins over the known list.
    let both = repository_with(
        &temp,
        authenticator()
            .with_known_snapshots([kept, added.snapshot_id])
            .with_revoked_snapshots([kept]),
    );
    let error = load_manifest(&both, kept).await.expect_err("revoked");
    assert!(not_admitted(&error, kept), "{error}");
}

/// Writes a manifest exactly as a repository writer without the host key can.
async fn write_raw_manifest(
    repository: &LocalBackupRepository,
    manifest: &mut BackupSnapshotManifest,
) {
    set_manifest_checksum(manifest).expect("checksum");
    repository
        .put_blob(
            &snapshot_manifest_key(manifest.snapshot_id),
            Bytes::from(serde_json::to_vec(manifest).expect("json")),
        )
        .await
        .expect("write manifest");
}

fn serialize_rows(rows: &[BackupRow]) -> Bytes {
    let mut jsonl = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut jsonl, row).expect("row json");
        jsonl.push(b'\n');
    }
    Bytes::from(compress_payload(&jsonl).expect("compress"))
}

fn row(table_name: &str, primary_key: &str, name: &str) -> BackupRow {
    let mut values = Map::new();
    values.insert("name".to_string(), Value::String(name.to_string()));
    BackupRow {
        table_name: table_name.to_string(),
        primary_key: primary_key.to_string(),
        row_hash: bytes_sha256_hex(primary_key.as_bytes()),
        values,
    }
}

struct MockObjectIndex {
    object: BackupObjectRef,
    bytes: Bytes,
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
        Ok(vec![self.object.clone()])
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn load_object(&self, _object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        Ok(self.bytes.clone())
    }
}

#[derive(Clone, Default)]
struct MockDatabase {
    tables: Vec<BackupTableExport>,
    changes: Vec<BackupChangeExport>,
    restored: Arc<Mutex<Vec<BackupTableExport>>>,
    restored_changes: Arc<Mutex<Vec<BackupChangeExport>>>,
}

impl MockDatabase {
    fn restored(&self) -> Vec<BackupTableExport> {
        self.restored.lock().expect("restored").clone()
    }

    fn restored_changes(&self) -> Vec<BackupChangeExport> {
        self.restored_changes.lock().expect("restored").clone()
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
            migration_version: "1".to_string(),
            schema_hash: "schema-hash".to_string(),
        })
    }

    async fn restore_target_is_empty(&self) -> Result<bool, BackupError> {
        Ok(true)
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

    async fn export_incremental(
        &self,
        _parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupChangeExport>, BackupError> {
        Ok(self.changes.clone())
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
        self.restored.lock().expect("restored").extend(tables);
        Ok(())
    }

    async fn restore_incremental(
        &self,
        changes: Vec<BackupChangeExport>,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.restored_changes
            .lock()
            .expect("restored")
            .extend(changes);
        Ok(())
    }
}

#[derive(Default)]
struct RecordingSink {
    restored: Mutex<Vec<BackupObjectRef>>,
}

impl RecordingSink {
    fn restored(&self) -> Vec<BackupObjectRef> {
        self.restored.lock().expect("restored").clone()
    }
}

#[async_trait]
impl graphql_orm_backup::RestoreObjectSink for RecordingSink {
    async fn restore_object(
        &self,
        object: BackupObjectRef,
        _bytes: Bytes,
    ) -> Result<(), BackupError> {
        self.restored.lock().expect("restored").push(object);
        Ok(())
    }
}

#[tokio::test]
async fn copied_snapshot_is_refused_by_another_repository_with_the_same_key() {
    let source_dir = TempDir::new().unwrap();
    let target_dir = TempDir::new().unwrap();
    let source = repository(&source_dir);
    let target = repository(&target_dir);
    let manifest = backup_with_object(&source, "media/source.txt").await;
    // Initialize an independent destination with the same host key.
    backup_with_object(&target, "media/target.txt").await;
    for key in source.list_blobs("snapshots").await.unwrap() {
        target
            .put_blob(&key, source.get_blob(&key).await.unwrap())
            .await
            .unwrap();
    }
    for key in source.list_blobs("objects").await.unwrap() {
        target
            .put_blob(&key, source.get_blob(&key).await.unwrap())
            .await
            .unwrap();
    }
    assert!(load_manifest(&target, manifest.snapshot_id).await.is_err());
    assert!(
        verify_manifest_and_objects(&target, &manifest)
            .await
            .is_err()
    );
    assert!(
        restore_snapshot(
            &target,
            &MockDatabase::default(),
            manifest.snapshot_id,
            RestoreContext::dry_run()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn pinned_format_two_backup_restores_without_an_identity_record() {
    let dir = TempDir::new().unwrap();
    let repo = repository(&dir);
    let mut manifest = backup_with_object(&repo, "media/legacy.txt").await;
    seal_format_two(&mut manifest);
    repo.put_blob(
        &snapshot_manifest_key(manifest.snapshot_id),
        Bytes::from(serde_json::to_vec(&manifest).unwrap()),
    )
    .await
    .unwrap();
    repo.delete_blob("repository-id").await.unwrap();
    let pinned = LocalBackupRepository::new(dir.path()).with_manifest_authenticator(
        authenticator().with_legacy_manifest_policy(LegacyManifestPolicy::TrustPinned(
            BTreeMap::from([(manifest.snapshot_id, manifest.checksum.clone())]),
        )),
    );
    load_manifest(&pinned, manifest.snapshot_id).await.unwrap();
    verify_manifest_and_objects(&pinned, &manifest)
        .await
        .unwrap();
    restore_snapshot(
        &pinned,
        &MockDatabase::default(),
        manifest.snapshot_id,
        RestoreContext::dry_run(),
    )
    .await
    .unwrap();
    assert!(
        !pinned
            .blob_exists(graphql_orm_backup::REPOSITORY_ID_KEY)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn copying_an_identity_record_cannot_change_the_hosts_repository_binding() {
    let source_dir = TempDir::new().unwrap();
    let target_dir = TempDir::new().unwrap();
    let source = repository(&source_dir);
    let target = repository(&target_dir);
    let manifest = backup_with_object(&source, "media/source.txt").await;
    backup_with_object(&target, "media/target.txt").await;
    for key in source.list_blobs("").await.unwrap() {
        target
            .put_blob(&key, source.get_blob(&key).await.unwrap())
            .await
            .unwrap();
    }
    assert!(load_manifest(&target, manifest.snapshot_id).await.is_err());
    assert!(
        verify_manifest_and_objects(&target, &manifest)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn identity_enrollment_refuses_an_existing_record_without_a_host_pin() {
    let dir = TempDir::new().unwrap();
    let repo = LocalBackupRepository::new(dir.path()).with_manifest_authenticator(authenticator());
    repo.put_blob(
        graphql_orm_backup::REPOSITORY_ID_KEY,
        Bytes::from(Uuid::new_v4().to_string()),
    )
    .await
    .unwrap();
    assert!(
        graphql_orm_backup::initialize_repository_identity(&repo)
            .await
            .is_err()
    );
}

struct ReplacingIdentity<'a>(&'a LocalBackupRepository);

#[async_trait]
impl BackupRepository for ReplacingIdentity<'_> {
    fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
        self.0.manifest_authenticator()
    }
    async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
        let created = self.0.put_blob_if_absent(key, body).await?;
        if created && key == graphql_orm_backup::REPOSITORY_ID_KEY {
            self.0
                .put_blob(key, Bytes::from(Uuid::from_u128(1).to_string()))
                .await?;
        }
        Ok(created)
    }
    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        self.0.put_blob(key, body).await
    }
    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        self.0.get_blob(key).await
    }
    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
        self.0.blob_exists(key).await
    }
    async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, BackupError> {
        self.0.list_blobs(prefix).await
    }
    async fn delete_blob(&self, key: &str) -> Result<(), BackupError> {
        self.0.delete_blob(key).await
    }
}

#[tokio::test]
async fn identity_enrollment_refuses_a_record_replaced_during_creation() {
    let dir = TempDir::new().unwrap();
    let repo = LocalBackupRepository::new(dir.path()).with_manifest_authenticator(authenticator());
    assert!(
        graphql_orm_backup::initialize_repository_identity(&ReplacingIdentity(&repo))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn identity_enrollment_creates_once_then_reopens_with_the_host_pin() {
    let dir = TempDir::new().unwrap();
    let bootstrap =
        LocalBackupRepository::new(dir.path()).with_manifest_authenticator(authenticator());
    let identity = graphql_orm_backup::initialize_repository_identity(&bootstrap)
        .await
        .unwrap();
    let pinned = LocalBackupRepository::new(dir.path())
        .with_manifest_authenticator(authenticator().with_repository_identity(identity));
    assert_eq!(
        graphql_orm_backup::initialize_repository_identity(&pinned)
            .await
            .unwrap(),
        identity
    );
    let manifest = backup_with_object(&pinned, "media/enrolled.txt").await;
    assert_eq!(
        manifest.authentication.as_ref().unwrap().repository_id,
        Some(identity)
    );
    load_manifest(&pinned, manifest.snapshot_id).await.unwrap();
}

fn seal_format_two(manifest: &mut BackupSnapshotManifest) {
    use hmac::{Hmac, Mac};
    manifest.format_version = 2;
    manifest.authentication = None;
    manifest.checksum.clear();
    let canonical = serde_json::to_vec(&*manifest).unwrap();
    let mut mac_key = [0u8; 32];
    hkdf::Hkdf::<sha2::Sha256>::new(
        Some(b"graphql-orm-backup manifest authentication"),
        &[7; 32],
    )
    .expand(b"manifest hmac-sha256 key v1", &mut mac_key)
    .unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&mac_key).unwrap();
    mac.update(b"graphql-orm-backup/manifest/hmac-sha256/v2\n");
    mac.update(&canonical);
    let tag: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    manifest.checksum = bytes_sha256_hex(&canonical);
    manifest.authentication = Some(
        serde_json::from_value(serde_json::json!({
            "algorithm": "HmacSha256", "key_id": authenticator().key_id(), "mac": tag,
        }))
        .unwrap(),
    );
}

/// A manifest's totals must match its payload entries and each table may
/// appear once; the host never seals one that does not, and a reader
/// refuses it (#540).
#[tokio::test]
async fn manifest_counts_and_duplicate_tables_are_refused() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    assert_eq!(manifest.database.table_count, 1);
    let trusting = legacy_repository(&temp, LegacyManifestPolicy::TrustUnauthenticated);

    let mut row_count = legacy(&manifest);
    row_count.database.row_count += 1;
    let mut table_count = legacy(&manifest);
    table_count.database.table_count += 1;
    let mut duplicate = legacy(&manifest);
    let repeated = duplicate.database.tables[0].clone();
    duplicate.database.row_count += repeated.row_count;
    duplicate.database.table_count += 1;
    duplicate.database.tables.push(repeated);
    for (case, forged) in [
        ("row count", row_count),
        ("table count", table_count),
        ("duplicate table", duplicate),
    ] {
        let mut sealed = forged.clone();
        sealed.format_version = manifest.format_version;
        let error = authenticate_manifest(&authenticator(), &mut sealed)
            .expect_err("inconsistent manifests are not sealed");
        assert!(
            matches!(error, BackupError::InvalidManifestEntry { .. }),
            "{case}: {error:?}"
        );
        let mut forged = forged;
        write_raw_manifest(&repository, &mut forged).await;
        let error = load_manifest(&trusting, manifest.snapshot_id)
            .await
            .expect_err("inconsistent manifests are refused");
        assert!(
            matches!(error, BackupError::InvalidManifestEntry { .. }),
            "{case}: {error:?}"
        );
    }
}

/// A sealed manifest whose payload holds another number of rows than its
/// entry states is refused before anything is restored (#540).
#[tokio::test]
async fn a_payload_with_another_row_count_than_its_entry_is_never_restored() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let mut forged = manifest.clone();
    forged.database.tables[0].row_count += 1;
    forged.database.row_count += 1;
    authenticate_manifest(
        repository
            .manifest_authenticator()
            .expect("repository authenticator"),
        &mut forged,
    )
    .expect("consistent counts are sealed");
    repository
        .put_blob(
            &snapshot_manifest_key(forged.snapshot_id),
            Bytes::from(serde_json::to_vec(&forged).expect("json")),
        )
        .await
        .expect("replace manifest");

    let target = MockDatabase::default();
    let error = restore_snapshot(
        &repository,
        &target,
        manifest.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("a payload with another row count is refused");
    let BackupError::RestoreStageFailed { progress, source } = error else {
        panic!("restore errors identify their stage");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Preparation);
    assert!(!progress.target_may_have_changed());
    assert!(
        matches!(*source, BackupError::InvalidManifestEntry { .. }),
        "{source:?}"
    );
    assert!(target.restored().is_empty());
}

/// An adapter that exports a table twice is refused before anything is
/// written: both exports would share one payload key (#540).
#[tokio::test]
async fn a_table_exported_twice_is_refused_before_any_write() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let before = walk(temp.path());
    let database = MockDatabase {
        tables: vec![
            BackupTableExport {
                table_name: "users".to_string(),
                rows: vec![row("users", "1", "Ada")],
            },
            BackupTableExport {
                table_name: "users".to_string(),
                rows: vec![row("users", "2", "Grace")],
            },
        ],
        ..MockDatabase::default()
    };
    let objects = MockObjectIndex {
        object: BackupObjectRef {
            object_id: Uuid::new_v4(),
            storage_key: "media/a.txt".to_string(),
            sha256_hex: bytes_sha256_hex(b"object bytes"),
            size_bytes: 12,
            mime_type: None,
        },
        bytes: Bytes::from_static(b"object bytes"),
    };
    let error = create_full_backup(
        &repository,
        &database,
        &objects,
        FullBackupRequest {
            snapshot_id: Uuid::new_v4(),
            created_at: 1_775_174_400,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect_err("a duplicated table is refused");
    assert!(
        matches!(error, BackupError::InvalidManifestEntry { .. }),
        "{error:?}"
    );
    let written: Vec<_> = walk(temp.path())
        .into_iter()
        .filter(|path| !before.contains(path))
        .map(|path| path.display().to_string())
        .filter(|path| path.contains("snapshots") || path.contains("objects"))
        .collect();
    assert!(written.is_empty(), "{written:?}");
}

/// A manifest cut short in the repository is refused, and restore applies
/// nothing (#540).
#[tokio::test]
async fn a_truncated_manifest_is_refused_and_never_restored() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let key = snapshot_manifest_key(manifest.snapshot_id);
    let stored = repository.get_blob(&key).await.expect("manifest");
    repository
        .put_blob(&key, stored.slice(..stored.len() / 2))
        .await
        .expect("truncate manifest");

    load_manifest(&repository, manifest.snapshot_id)
        .await
        .expect_err("a truncated manifest is refused");
    let target = MockDatabase::default();
    restore_snapshot(
        &repository,
        &target,
        manifest.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("a truncated manifest is never restored");
    assert!(target.restored().is_empty());
}

/// A payload cut short in the repository fails verification and restore by
/// its checksum, and restore applies nothing (#540).
#[tokio::test]
async fn a_truncated_payload_fails_verification_and_is_never_restored() {
    let temp = TempDir::new().expect("temp dir");
    let repository = repository(&temp);
    let manifest = backup_with_object(&repository, "media/a.txt").await;
    let table_key = manifest.database.tables[0].content_key.clone();
    let stored = repository.get_blob(&table_key).await.expect("payload");
    repository
        .put_blob(&table_key, stored.slice(..stored.len() - 1))
        .await
        .expect("truncate payload");

    let error = verify_manifest_and_objects(&repository, &manifest)
        .await
        .expect_err("a truncated payload fails verification");
    assert!(
        matches!(error, BackupError::ChecksumMismatch { ref key, .. } if *key == table_key),
        "{error:?}"
    );
    let target = MockDatabase::default();
    let error = restore_snapshot(
        &repository,
        &target,
        manifest.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("a truncated payload is never restored");
    assert!(
        matches!(
            restore_source(error),
            BackupError::ChecksumMismatch { ref key, .. } if *key == table_key
        ),
        "the payload's checksum refuses it"
    );
    assert!(target.restored().is_empty());
}

// ---- Review #1089 reproductions (not part of the PR) ----

async fn review_1089_chain(
    inner: &LocalBackupRepository,
    change: BackupChangeExport,
) -> (BackupSnapshotManifest, BackupSnapshotManifest) {
    let full = backup_with_object(inner, "media/a.txt").await;
    let source = MockDatabase {
        changes: vec![change],
        ..MockDatabase::default()
    };
    let incremental = create_incremental_backup(
        inner,
        &source,
        &MockObjectIndex {
            object: entry_ref(&full.objects[0]),
            bytes: Bytes::from_static(b"object bytes"),
        },
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: full.snapshot_id,
            created_at: full.created_at + 1,
            app_id: full.app_id.clone(),
            app_version: full.app_version.clone(),
        },
    )
    .await
    .expect("incremental backup")
    .manifest;
    (full, incremental)
}

/// R1: a corrupt payload later in the chain must be refused before any stage
/// is applied (origin/main verified the whole chain in the Validation phase).
#[tokio::test]
async fn review_1089_r1_corrupt_later_chain_payload_refused_before_any_write() {
    let temp = TempDir::new().expect("temp dir");
    let inner = repository(&temp);
    let (_full, incremental) = review_1089_chain(
        &inner,
        BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "2".to_string(),
            action: graphql_orm_backup::BackupChangeAction::Create,
            row: Some(row("users", "2", "Grace")),
            changed_at: 1_775_174_450,
        },
    )
    .await;
    let change_key = incremental.database.changes[0].content_key.clone();
    inner
        .put_blob(&change_key, Bytes::from_static(b"corrupted change payload"))
        .await
        .expect("corrupt the stored change payload");

    let target = MockDatabase::default();
    let error = restore_snapshot(
        &inner,
        &target,
        incremental.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("corrupt chain refused");
    let BackupError::RestoreStageFailed { progress, .. } = error else {
        panic!("restore errors identify their stage");
    };
    assert!(
        target.restored().is_empty(),
        "full stage was applied before the corrupt incremental payload was detected: phase {:?}, completed {:?}",
        progress.phase,
        progress.completed_manifest_ids
    );
    assert_eq!(progress.phase, RestoreFailurePhase::Validation);
    assert!(progress.completed_manifest_ids.is_empty());
}

/// R2: restore_snapshot on origin/main refused a snapshot whose object blob is
/// corrupt before writing any row.
#[tokio::test]
async fn review_1089_r2_corrupt_object_blob_refused_before_database_write() {
    let temp = TempDir::new().expect("temp dir");
    let inner = repository(&temp);
    let full = backup_with_object(&inner, "media/a.txt").await;
    inner
        .put_blob(
            &full.objects[0].content_key,
            Bytes::from_static(b"corrupted object"),
        )
        .await
        .expect("corrupt the stored object blob");
    let target = MockDatabase::default();
    let result = restore_snapshot(
        &inner,
        &target,
        full.snapshot_id,
        RestoreContext::empty_database(),
    )
    .await;
    assert!(
        result.is_err() && target.restored().is_empty(),
        "snapshot with a corrupt object blob restored its rows: ok={} rows_applied={}",
        result.is_ok(),
        !target.restored().is_empty()
    );
}

/// Compaction of a chain containing a row-less Create change fails closed (#1130).
#[tokio::test]
async fn review_1089_r4_rowless_create_change_compaction() {
    let temp = TempDir::new().expect("temp dir");
    let inner = repository(&temp);
    let (_full, incremental) = review_1089_chain(
        &inner,
        BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "2".to_string(),
            action: graphql_orm_backup::BackupChangeAction::Create,
            row: None,
            changed_at: 1_775_174_450,
        },
    )
    .await;
    let err = compact_chain(&inner, compact_request(incremental.snapshot_id))
        .await
        .expect_err("row-less Create change must be refused during compaction");
    assert!(
        matches!(
            err,
            BackupError::MissingCompactionChangeRow {
                snapshot_id,
                ref table_name,
                ref primary_key,
                action: graphql_orm_backup::BackupChangeAction::Create,
            } if snapshot_id == incremental.snapshot_id
                && table_name == "users"
                && primary_key == "2"
        ),
        "expected MissingCompactionChangeRow, got {err:?}"
    );
}

/// Delegates to a local repository; deleting the manifest fails at once while
/// other deletes are in flight for a few scheduler turns.
struct InFlightDeleteRepository {
    inner: LocalBackupRepository,
    started: Arc<std::sync::atomic::AtomicUsize>,
    completed: Arc<std::sync::atomic::AtomicUsize>,
    fail_manifest_delete: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl BackupRepository for InFlightDeleteRepository {
    fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
        self.inner.manifest_authenticator()
    }
    async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
        self.inner.get_blob_stream(key).await
    }
    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        self.inner.get_blob(key).await
    }
    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        self.inner.put_blob(key, body).await
    }
    async fn put_blob_stream(&self, key: &str, body: StorageByteStream) -> Result<(), BackupError> {
        self.inner.put_blob_stream(key, body).await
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
    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
        self.inner.blob_exists(key).await
    }
    async fn list_blobs(&self, prefix: &str) -> Result<Vec<String>, BackupError> {
        self.inner.list_blobs(prefix).await
    }
    async fn delete_blob_once(&self, key: &str) -> Result<(), BackupError> {
        self.inner.delete_blob_once(key).await
    }
    async fn delete_blob(&self, key: &str) -> Result<(), BackupError> {
        use std::sync::atomic::Ordering;
        if self.fail_manifest_delete.load(Ordering::SeqCst) && key.ends_with("manifest.json") {
            return Err(BackupError::UnsupportedOperation {
                operation: "injected manifest delete failure".to_string(),
            });
        }
        self.started.fetch_add(1, Ordering::SeqCst);
        // A request that is on the wire: it lands after a few turns.
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        let result = self.inner.delete_blob(key).await;
        self.completed.fetch_add(1, Ordering::SeqCst);
        result
    }
}

/// R3: a failing delete must not abandon other deletes mid-request (they can
/// still land after the repository lock is released).
#[tokio::test]
async fn review_1089_r3_failed_delete_does_not_abandon_in_flight_deletes() {
    use std::sync::atomic::Ordering;
    let temp = TempDir::new().expect("temp dir");
    let repo = InFlightDeleteRepository {
        inner: repository(&temp),
        started: Arc::default(),
        completed: Arc::default(),
        fail_manifest_delete: std::sync::atomic::AtomicBool::new(false),
    };
    let full = try_backup(&repo, "media/a.txt").await.expect("backup");
    repo.fail_manifest_delete.store(true, Ordering::SeqCst);
    let error = delete_snapshot(&repo, full.snapshot_id, &RepositoryLockOptions::default())
        .await
        .expect_err("injected failure");
    assert!(
        matches!(error, BackupError::UnsupportedOperation { .. }),
        "{error:?}"
    );
    let lock_released = !repo
        .inner
        .blob_exists(graphql_orm_backup::REPOSITORY_LOCK_KEY)
        .await
        .expect("exists");
    assert_eq!(
        repo.started.load(Ordering::SeqCst),
        repo.completed.load(Ordering::SeqCst),
        "a delete that started was dropped mid-request (lock released: {lock_released})"
    );
}

/// Counts database payload writes; delegates everything else.
struct PayloadPutCounter {
    inner: LocalBackupRepository,
    puts: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl BackupRepository for PayloadPutCounter {
    fn capacity_limits(&self) -> graphql_orm_backup::BackupCapacityLimits {
        self.inner.capacity_limits()
    }
    fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
        self.inner.manifest_authenticator()
    }
    async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
        self.inner.get_blob_stream(key).await
    }
    async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
        self.inner.get_blob(key).await
    }
    async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
        if key.contains("/database/") {
            self.puts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.put_blob(key, body).await
    }
    async fn put_blob_stream(&self, key: &str, body: StorageByteStream) -> Result<(), BackupError> {
        self.inner.put_blob_stream(key, body).await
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
    async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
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

/// Streaming full backup enforces `stage_bytes` across tables, refuses the
/// snapshot with `BackupCapacityExceeded`, and removes any earlier table
/// payloads it uploaded before returning (#1130).
#[tokio::test]
async fn review_1089_r5_stage_limit_refused_before_any_payload_write() {
    let temp = TempDir::new().expect("temp dir");
    let repo = PayloadPutCounter {
        inner: repository(&temp).with_capacity_limits(graphql_orm_backup::BackupCapacityLimits {
            stage_bytes: BackupByteLimit::Bytes(700),
            ..graphql_orm_backup::BackupCapacityLimits::default()
        }),
        puts: Arc::default(),
    };
    let table = |name: &str| BackupTableExport {
        table_name: name.to_string(),
        rows: (0..3)
            .map(|n| row(name, &n.to_string(), "a name of moderate length"))
            .collect(),
    };
    let database = MockDatabase {
        tables: vec![table("alpha"), table("beta")],
        ..MockDatabase::default()
    };
    let bytes = Bytes::from_static(b"object bytes");
    let objects = MockObjectIndex {
        object: BackupObjectRef {
            object_id: Uuid::new_v4(),
            storage_key: "media/a.txt".to_string(),
            sha256_hex: bytes_sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
            mime_type: None,
        },
        bytes,
    };
    let snapshot_id = Uuid::new_v4();
    let error = create_full_backup(
        &repo,
        &database,
        &objects,
        FullBackupRequest {
            snapshot_id,
            created_at: 1_775_174_400,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect_err("stage limit exceeded");
    assert!(
        matches!(error, BackupError::BackupCapacityExceeded { .. }),
        "{error:?}"
    );
    assert!(
        repo.puts.load(std::sync::atomic::Ordering::SeqCst) <= 1,
        "at most the first table that fit within stage_bytes may be streamed before table 2 fails"
    );
    assert!(
        repo.list_blobs(&format!("snapshots/{snapshot_id}/"))
            .await
            .expect("list snapshot blobs")
            .is_empty(),
        "failed streaming backup must clean up any table payloads written before stage_bytes failed"
    );
}

/// F2 opt-in: SkipObjects skips object blob verification while F1 still refuses
/// a corrupt later chain DB payload in Validation before any write.
#[tokio::test]
async fn restore_snapshot_skip_objects_still_validates_chain_db_payloads_before_write() {
    let temp = TempDir::new().expect("temp dir");
    let inner = repository(&temp);
    let (full, incremental) = review_1089_chain(
        &inner,
        BackupChangeExport {
            table_name: "users".to_string(),
            primary_key: "2".to_string(),
            action: graphql_orm_backup::BackupChangeAction::Create,
            row: Some(row("users", "2", "Grace")),
            changed_at: 1_775_174_450,
        },
    )
    .await;
    // Corrupt the object blob: SkipObjects opt-in restores DB rows without
    // reading the object blob.
    inner
        .put_blob(
            &full.objects[0].content_key,
            Bytes::from_static(b"corrupted object"),
        )
        .await
        .expect("corrupt object");
    let skip_config = graphql_orm_backup::RestoreSnapshotConfig::default()
        .with_object_verification(graphql_orm_backup::RestoreObjectVerification::SkipObjects);
    let target = MockDatabase::default();
    graphql_orm_backup::restore_snapshot_with_config(
        &inner,
        &target,
        incremental.snapshot_id,
        RestoreContext::empty_database(),
        &skip_config,
    )
    .await
    .expect("SkipObjects restores DB rows despite corrupt object");
    assert!(!target.restored().is_empty());

    // Now also corrupt the later incremental change payload: even with
    // SkipObjects, Validation refuses it before writing anything.
    let change_key = incremental.database.changes[0].content_key.clone();
    inner
        .put_blob(&change_key, Bytes::from_static(b"corrupted change payload"))
        .await
        .expect("corrupt change payload");
    let target2 = MockDatabase::default();
    let error = graphql_orm_backup::restore_snapshot_with_config(
        &inner,
        &target2,
        incremental.snapshot_id,
        RestoreContext::empty_database(),
        &skip_config,
    )
    .await
    .expect_err("corrupt change payload refused even with SkipObjects");
    let BackupError::RestoreStageFailed { progress, .. } = error else {
        panic!("restore errors identify their stage");
    };
    assert_eq!(progress.phase, RestoreFailurePhase::Validation);
    assert!(progress.completed_manifest_ids.is_empty());
    assert!(target2.restored().is_empty());
}

/// F3: `prune` also awaits every in-flight delete before releasing the lock.
#[tokio::test]
async fn prune_failed_delete_does_not_abandon_in_flight_deletes() {
    use std::sync::atomic::Ordering;
    let temp = TempDir::new().expect("temp dir");
    let repo = InFlightDeleteRepository {
        inner: repository(&temp),
        started: Arc::default(),
        completed: Arc::default(),
        fail_manifest_delete: std::sync::atomic::AtomicBool::new(false),
    };
    let _first = try_backup(&repo, "media/a.txt")
        .await
        .expect("first backup");
    let _second = try_backup(&repo, "media/b.txt")
        .await
        .expect("second backup");
    repo.fail_manifest_delete.store(true, Ordering::SeqCst);
    let error = prune(
        &repo,
        &KeepPolicy {
            keep_last: 1,
            ..KeepPolicy::default()
        },
    )
    .await
    .expect_err("injected failure");
    assert!(
        matches!(error, BackupError::UnsupportedOperation { .. }),
        "{error:?}"
    );
    let lock_released = !repo
        .inner
        .blob_exists(graphql_orm_backup::REPOSITORY_LOCK_KEY)
        .await
        .expect("exists");
    assert_eq!(
        repo.started.load(Ordering::SeqCst),
        repo.completed.load(Ordering::SeqCst),
        "a prune delete that started was dropped mid-request (lock released: {lock_released})"
    );
}

/// F5: incremental backup and compaction also check stage limits before any
/// database payload write.
#[tokio::test]
async fn incremental_and_compaction_stage_limit_refused_before_any_payload_write() {
    let temp = TempDir::new().expect("temp dir");
    let base_repo = repository(&temp);
    let full = backup_with_object(&base_repo, "media/a.txt").await;
    let limited_repo = PayloadPutCounter {
        inner: base_repo
            .clone()
            .with_capacity_limits(graphql_orm_backup::BackupCapacityLimits {
                stage_bytes: BackupByteLimit::Bytes(1000),
                ..graphql_orm_backup::BackupCapacityLimits::default()
            }),
        puts: Arc::default(),
    };
    let make_changes = |table: &str| {
        (0..3)
            .map(|n| BackupChangeExport {
                table_name: table.to_string(),
                primary_key: n.to_string(),
                action: graphql_orm_backup::BackupChangeAction::Create,
                row: Some(row(table, &n.to_string(), "a name of moderate length")),
                changed_at: full.created_at + 1,
            })
            .collect::<Vec<_>>()
    };
    let mut changes = make_changes("alpha");
    changes.extend(make_changes("beta"));
    let inc_source = MockDatabase {
        changes,
        ..MockDatabase::default()
    };
    let bytes = Bytes::from_static(b"object bytes");
    let objects = MockObjectIndex {
        object: entry_ref(&full.objects[0]),
        bytes,
    };
    let error = create_incremental_backup(
        &limited_repo,
        &inc_source,
        &objects,
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: full.snapshot_id,
            created_at: full.created_at + 1,
            app_id: full.app_id.clone(),
            app_version: full.app_version.clone(),
        },
    )
    .await
    .expect_err("incremental stage limit exceeded");
    assert!(
        matches!(error, BackupError::BackupCapacityExceeded { .. }),
        "{error:?}"
    );
    assert_eq!(
        limited_repo.puts.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "an incremental payload was written before the stage limit refused the backup"
    );

    // Now test compaction stage limit: full has table `alpha` (~540 B),
    // incremental adds table `beta` (~795 B); each fits an 850 B stage limit on
    // its own, while the compacted synthetic full merges both (~1080 B > 850 B)
    // and must fail before writing any payload.
    let compact_temp = TempDir::new().expect("compact temp dir");
    let compact_repo = PayloadPutCounter {
        inner: repository(&compact_temp).with_capacity_limits(
            graphql_orm_backup::BackupCapacityLimits {
                stage_bytes: BackupByteLimit::Bytes(850),
                ..graphql_orm_backup::BackupCapacityLimits::default()
            },
        ),
        puts: Arc::default(),
    };
    let full_db = MockDatabase {
        tables: vec![BackupTableExport {
            table_name: "alpha".to_string(),
            rows: (0..3)
                .map(|n| row("alpha", &n.to_string(), "a name of moderate length"))
                .collect(),
        }],
        ..MockDatabase::default()
    };
    let compact_full = create_full_backup(
        &compact_repo,
        &full_db,
        &objects,
        FullBackupRequest {
            snapshot_id: Uuid::new_v4(),
            created_at: 1_775_174_400,
            app_id: "example-app".to_string(),
            app_version: "0.1.0".to_string(),
        },
    )
    .await
    .expect("single-table full fits 700 B stage")
    .manifest;
    let inc_beta_db = MockDatabase {
        changes: make_changes("beta"),
        ..MockDatabase::default()
    };
    let compact_inc = create_incremental_backup(
        &compact_repo,
        &inc_beta_db,
        &objects,
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: compact_full.snapshot_id,
            created_at: compact_full.created_at + 1,
            app_id: compact_full.app_id.clone(),
            app_version: compact_full.app_version.clone(),
        },
    )
    .await
    .expect("single-table incremental fits 700 B stage")
    .manifest;
    compact_repo
        .puts
        .store(0, std::sync::atomic::Ordering::SeqCst);
    let error = compact_chain(&compact_repo, compact_request(compact_inc.snapshot_id))
        .await
        .expect_err("compaction stage limit exceeded");
    assert!(
        matches!(error, BackupError::BackupCapacityExceeded { .. }),
        "{error:?}"
    );
    assert_eq!(
        compact_repo.puts.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a compacted payload was written before the stage limit refused compaction"
    );
}

/// Historical format-1 and format-2 snapshots keep advisory object sizes across
/// verification, restore, and compaction, while mixed-provenance compaction
/// chains enforce manifest object-size bounds on format-3 entries (and keep the
/// smallest authenticated ceiling when multiple format-3 manifests reference a
/// shared content key) without breaking legacy base entries (#1074).
#[tokio::test]
async fn historical_formats_and_mixed_provenance_compaction_honor_object_size_bounds() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Format-1 (pinned) and Format-2 (pinned) with understated advisory size_bytes=1
    //    both verify, restore, and compact with true measured output sizes.
    for is_format_two in [false, true] {
        let dir = TempDir::new().unwrap();
        let repo = repository(&dir);
        let original = backup_with_object(&repo, "media/legacy.txt").await;
        let actual_size = b"object bytes".len() as u64;
        let mut historical = if is_format_two {
            let mut m = original.clone();
            m.objects[0].size_bytes = 1;
            seal_format_two(&mut m);
            m
        } else {
            let mut m = legacy(&original);
            m.objects[0].size_bytes = 1;
            set_manifest_checksum(&mut m).unwrap();
            m
        };
        write_raw_manifest(&repo, &mut historical).await;

        let pinned = legacy_repository(
            &dir,
            LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
                historical.snapshot_id,
                historical.checksum.clone(),
            )])),
        );
        verify_manifest_and_objects(&pinned, &historical)
            .await
            .expect("historical format-1/2 verifies with advisory size");
        let restore_dir = TempDir::new().unwrap();
        let live_store: Arc<dyn BlobStore> = Arc::new(LocalStorageBackend::new(restore_dir.path()));
        let sink = BlobStoreRestoreObjectSink::new(
            Arc::clone(&live_store),
            RestoreKeyScope::prefixes(["media"]).unwrap(),
        );
        restore_objects(&pinned, &historical, &sink)
            .await
            .expect("historical format-1/2 restores with advisory size");
        assert_eq!(read(&live_store, "media/legacy.txt").await, "object bytes");

        let compacted = compact_chain(&pinned, compact_request(historical.snapshot_id))
            .await
            .expect("historical format-1/2 compacts with advisory size");
        assert_eq!(compacted.manifest.objects[0].size_bytes, actual_size);
    }

    // 2. Mixed-provenance compaction: format-2 pinned base (understated size_bytes=1)
    //    plus format-3 incremental (measured size_bytes=8). Compaction verifies each
    //    unique object once, allows the format-2 base entry to measure its real size,
    //    and enforces the recorded 8-byte bound on the format-3 incremental entry.
    let dir = TempDir::new().unwrap();
    let repo = repository(&dir);
    let base_original = backup_with_object(&repo, "media/base.txt").await;
    let base_actual_size = b"object bytes".len() as u64;
    let mut base_v2 = base_original.clone();
    base_v2.objects[0].size_bytes = 1;
    seal_format_two(&mut base_v2);
    write_raw_manifest(&repo, &mut base_v2).await;

    let pinned_base_repo = legacy_repository(
        &dir,
        LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
            base_v2.snapshot_id,
            base_v2.checksum.clone(),
        )])),
    );
    let inc_bytes = Bytes::from_static(b"original");
    let inc_object = BackupObjectRef {
        object_id: Uuid::new_v4(),
        storage_key: "media/inc.txt".to_string(),
        sha256_hex: bytes_sha256_hex(&inc_bytes),
        size_bytes: inc_bytes.len() as u64,
        mime_type: None,
    };
    struct IncrementalObjectIndex {
        object: BackupObjectRef,
        bytes: Bytes,
    }
    #[async_trait]
    impl BackupObjectIndex for IncrementalObjectIndex {
        async fn objects_from_incremental_export(
            &self,
            _parent_snapshot_id: Uuid,
            _changes: &[BackupChangeExport],
        ) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(vec![self.object.clone()])
        }
        async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(vec![self.object.clone()])
        }
        async fn list_objects_for_incremental_backup(
            &self,
            _since_snapshot_id: Uuid,
        ) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(vec![self.object.clone()])
        }
        async fn load_object(&self, _object: &BackupObjectRef) -> Result<Bytes, BackupError> {
            Ok(self.bytes.clone())
        }
    }

    let inc = create_incremental_backup(
        &pinned_base_repo,
        &MockDatabase::default(),
        &IncrementalObjectIndex {
            object: inc_object,
            bytes: inc_bytes.clone(),
        },
        IncrementalBackupRequest {
            snapshot_id: Uuid::new_v4(),
            parent_snapshot_id: base_v2.snapshot_id,
            created_at: base_v2.created_at + 1,
            app_id: base_v2.app_id.clone(),
            app_version: base_v2.app_version.clone(),
        },
    )
    .await
    .expect("create format-3 incremental over pinned format-2 base")
    .manifest;
    let inc_content_key = inc.objects[0].content_key.clone();

    struct MixedCompactionRepo {
        inner: LocalBackupRepository,
        target_key: String,
        reads: Mutex<Vec<Vec<Bytes>>>,
        chunks_read: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl BackupRepository for MixedCompactionRepo {
        fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
            self.inner.manifest_authenticator()
        }
        async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
            self.inner.put_blob(key, body).await
        }
        async fn put_blob_stream(
            &self,
            key: &str,
            body: StorageByteStream,
        ) -> Result<(), BackupError> {
            self.inner.put_blob_stream(key, body).await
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
            if key == self.target_key {
                let mut reads = self.reads.lock().unwrap();
                if !reads.is_empty() {
                    let chunks = reads.remove(0);
                    let chunks_read = Arc::clone(&self.chunks_read);
                    let stream = futures_util::stream::iter(chunks.into_iter().map(move |chunk| {
                        chunks_read.fetch_add(1, Ordering::SeqCst);
                        Ok(chunk)
                    }));
                    return Ok(StorageByteStream::new(Box::pin(stream)));
                }
            }
            self.inner.get_blob_stream(key).await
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

    // Clean mixed-provenance compaction verifies each unique object once and
    // records true sizes for both the format-2 base and format-3 incremental.
    let chunks_read = Arc::new(AtomicUsize::new(0));
    let mixed_repo = MixedCompactionRepo {
        inner: pinned_base_repo,
        target_key: inc_content_key.clone(),
        reads: Mutex::new(vec![vec![inc_bytes.slice(..4), inc_bytes.slice(4..)]]),
        chunks_read: Arc::clone(&chunks_read),
    };
    let compacted = compact_chain(&mixed_repo, compact_request(inc.snapshot_id))
        .await
        .expect("mixed-provenance compaction succeeds");
    assert_eq!(chunks_read.load(Ordering::SeqCst), 2);
    assert_eq!(compacted.manifest.objects.len(), 2);
    let base_entry = compacted
        .manifest
        .objects
        .iter()
        .find(|entry| entry.storage_key == "media/base.txt")
        .expect("base object preserved");
    let inc_entry = compacted
        .manifest
        .objects
        .iter()
        .find(|entry| entry.storage_key == "media/inc.txt")
        .expect("incremental object preserved");
    assert_eq!(base_entry.size_bytes, base_actual_size);
    assert_eq!(inc_entry.size_bytes, 8);

    // Chunk-aligned trailing bytes on the format-3 incremental object fail
    // compaction with CapacityExceeded without polling further chunks.
    let chunks_read = Arc::new(AtomicUsize::new(0));
    let trailing_mixed_repo = MixedCompactionRepo {
        inner: legacy_repository(
            &dir,
            LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
                base_v2.snapshot_id,
                base_v2.checksum.clone(),
            )])),
        ),
        target_key: inc_content_key.clone(),
        reads: Mutex::new(vec![vec![
            inc_bytes.slice(..4),
            inc_bytes.slice(4..),
            Bytes::from_static(b"tail"),
            Bytes::from_static(b"unread"),
        ]]),
        chunks_read: Arc::clone(&chunks_read),
    };
    let error = compact_chain(&trailing_mixed_repo, compact_request(inc.snapshot_id))
        .await
        .expect_err(
            "format-3 entry must reject chunk-aligned trailing bytes during mixed compaction",
        );
    assert!(matches!(
        error,
        BackupError::CapacityExceeded { limit_bytes: 8 }
    ));
    assert_eq!(chunks_read.load(Ordering::SeqCst), 3);

    // A straddling chunk past the format-3 entry's recorded size also fails closed.
    let chunks_read = Arc::new(AtomicUsize::new(0));
    let failing_mixed_repo = MixedCompactionRepo {
        inner: legacy_repository(
            &dir,
            LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
                base_v2.snapshot_id,
                base_v2.checksum.clone(),
            )])),
        ),
        target_key: inc_content_key,
        reads: Mutex::new(vec![vec![
            Bytes::from_static(b"original-tail"),
            Bytes::from_static(b"unread"),
        ]]),
        chunks_read: Arc::clone(&chunks_read),
    };
    let error = compact_chain(&failing_mixed_repo, compact_request(inc.snapshot_id))
        .await
        .expect_err("format-3 entry must enforce bound during mixed compaction");
    assert!(matches!(
        error,
        BackupError::CapacityExceeded { limit_bytes: 8 }
    ));
    assert_eq!(chunks_read.load(Ordering::SeqCst), 1);

    // 3. Shared content key across two enforcing format-3 manifests uses the
    //    smallest recorded authenticated size across the chain.
    let mut tighter_inc = inc.clone();
    tighter_inc.snapshot_id = Uuid::new_v4();
    tighter_inc.parent_snapshot_id = Some(inc.snapshot_id);
    tighter_inc.created_at = inc.created_at + 1;
    tighter_inc.objects[0].size_bytes = 4;
    graphql_orm_backup::authenticate_manifest(
        repo.manifest_authenticator().expect("repo authenticator"),
        &mut tighter_inc,
    )
    .expect("seal tighter format-3 child");
    write_raw_manifest(&repo, &mut tighter_inc).await;
    let chain_repo = legacy_repository(
        &dir,
        LegacyManifestPolicy::TrustPinned(BTreeMap::from([(
            base_v2.snapshot_id,
            base_v2.checksum.clone(),
        )])),
    );
    let error = compact_chain(&chain_repo, compact_request(tighter_inc.snapshot_id))
        .await
        .expect_err("smallest authenticated size in chain must win");
    assert!(matches!(
        error,
        BackupError::CapacityExceeded { limit_bytes: 4 }
    ));
}
