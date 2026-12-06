//! Byte limits for buffered reads, decompression, and streaming fallback.

// `LocalBackupRepository::new` does not exist on Windows; see
// `new_trusted_windows_root`.
#![cfg(not(windows))]

use bytes::Bytes;
use graphql_orm_backup::{
    BackupByteLimit, BackupError, collect_backup_stream, decompress_payload_with_limit,
};
use graphql_orm_storage::StorageByteStream;

fn stream(chunks: &[&'static [u8]]) -> StorageByteStream {
    let values: Vec<_> = chunks
        .iter()
        .map(|chunk| Ok(Bytes::from_static(chunk)))
        .collect();
    StorageByteStream::new(Box::pin(futures_util::stream::iter(values)))
}

#[tokio::test]
async fn collector_checks_actual_chunks_and_aggregate_without_trusting_size_hint() {
    for body in [stream(&[b"oversized"]), stream(&[b"abc", b"def"])] {
        assert!(matches!(
            collect_backup_stream(body, BackupByteLimit::Bytes(5)).await,
            Err(BackupError::CapacityExceeded { limit_bytes: 5 })
        ));
    }
    let lying = StorageByteStream::with_size_hint(
        Box::pin(futures_util::stream::once(async {
            Ok(Bytes::from_static(b"too large"))
        })),
        1,
    );
    assert!(matches!(
        collect_backup_stream(lying, BackupByteLimit::Bytes(2)).await,
        Err(BackupError::CapacityExceeded { .. })
    ));
    assert_eq!(
        collect_backup_stream(stream(&[b"abc", b"de"]), BackupByteLimit::Bytes(5))
            .await
            .expect("exact boundary"),
        b"abcde"[..]
    );
    assert_eq!(
        collect_backup_stream(stream(&[b"abc", b"def"]), BackupByteLimit::Unbounded)
            .await
            .expect("explicit opt in"),
        b"abcdef"[..]
    );
}

#[test]
fn decompression_rejects_expansion_and_allows_reviewed_larger_limits() {
    let plain = vec![b'x'; 32 * 1024];
    use std::io::Write;
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 0).expect("owned encoder");
    encoder
        .window_log(10)
        .expect("1 KiB history window isolates output cap");
    encoder.write_all(&plain).expect("compress owned fixture");
    let compressed = encoder.finish().expect("finish owned fixture");
    assert!(compressed.len() < 1024);
    assert!(matches!(
        decompress_payload_with_limit(&compressed, BackupByteLimit::Bytes(1024)),
        Err(BackupError::CapacityExceeded { limit_bytes: 1024 })
    ));
    assert_eq!(
        decompress_payload_with_limit(&compressed, BackupByteLimit::Bytes(plain.len() as u64))
            .expect("reviewed finite limit"),
        plain
    );
}

#[cfg(feature = "local")]
#[tokio::test]
async fn native_repository_streams_while_buffered_read_obeys_configured_limit() {
    use graphql_orm_backup::{BackupCapacityLimits, BackupRepository, LocalBackupRepository};
    let root = tempfile::TempDir::new().expect("owned repository");
    let repository = LocalBackupRepository::new(root.path())
        .with_manifest_authenticator(test_manifest_authenticator())
        .with_capacity_limits(BackupCapacityLimits {
            buffered_bytes: BackupByteLimit::Bytes(3),
            ..BackupCapacityLimits::default()
        });
    repository
        .put_blob_stream("payload", stream(&[b"abc", b"def"]))
        .await
        .expect("native write bypasses compatibility buffering");
    assert!(matches!(
        repository.get_blob("payload").await,
        Err(BackupError::CapacityExceeded { limit_bytes: 3 })
    ));
    assert_eq!(
        collect_backup_stream(
            repository
                .get_blob_stream("payload")
                .await
                .expect("native read"),
            BackupByteLimit::Bytes(6)
        )
        .await
        .expect("explicit streaming consumer limit"),
        b"abcdef"[..]
    );
}

#[tokio::test]
async fn buffered_sink_rejects_oversized_body_before_calling_legacy_sink() {
    use async_trait::async_trait;
    use graphql_orm_backup::{BackupObjectRef, RestoreObjectSink};
    struct NeverWrite;
    #[async_trait]
    impl RestoreObjectSink for NeverWrite {
        fn buffered_byte_limit(&self) -> BackupByteLimit {
            BackupByteLimit::Bytes(2)
        }
        async fn restore_object(&self, _: BackupObjectRef, _: Bytes) -> Result<(), BackupError> {
            panic!("over-limit fallback must not invoke buffered sink")
        }
    }
    let object = BackupObjectRef {
        object_id: uuid::Uuid::nil(),
        storage_key: "owned-object".to_string(),
        sha256_hex: String::new(),
        size_bytes: 4,
        mime_type: None,
    };
    assert!(matches!(
        NeverWrite
            .restore_object_stream(object, stream(&[b"abcd"]))
            .await,
        Err(BackupError::CapacityExceeded { limit_bytes: 2 })
    ));
}

#[test]
fn decoder_rejects_oversized_history_window_before_reading_output() {
    // Zstd frame: magic; no single segment/content size; 2 MiB window;
    // final empty raw block. It expands to zero bytes but requests a large window.
    let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58, 0x01, 0x00, 0x00];
    assert!(matches!(
        decompress_payload_with_limit(&frame, BackupByteLimit::Bytes(1024)),
        Err(BackupError::Compression { .. })
    ));
    assert!(
        decompress_payload_with_limit(&frame, BackupByteLimit::Unbounded)
            .expect("valid empty frame with explicitly accepted library window policy")
            .is_empty()
    );
}

#[cfg(feature = "local")]
fn test_manifest_authenticator() -> graphql_orm_backup::ManifestAuthenticator {
    graphql_orm_backup::ManifestAuthenticator::new(
        graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).expect("test manifest key"),
    )
    .with_repository_identity(uuid::Uuid::from_u128(1))
}

#[tokio::test]
async fn verify_rejects_oversized_table_and_change_payloads_before_draining() {
    use async_trait::async_trait;
    use graphql_orm_backup::{
        BACKUP_FORMAT_VERSION, BackupCapacityLimits, BackupCompression, BackupKind,
        BackupRepository, BackupSnapshotManifest, DatabaseBackupManifest, ManifestAuthenticator,
        ManifestKey, RepositoryLockMode, TableBackupEntry, VerificationOptions,
        authenticate_manifest, verify_manifest_and_objects_with_options,
        verify_object_checksums_with_options,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct OversizedPayloadRepo {
        polled: Arc<AtomicUsize>,
        authenticator: ManifestAuthenticator,
        limit: BackupByteLimit,
    }

    #[async_trait]
    impl BackupRepository for OversizedPayloadRepo {
        fn capacity_limits(&self) -> BackupCapacityLimits {
            BackupCapacityLimits {
                buffered_bytes: self.limit,
                ..BackupCapacityLimits::default()
            }
        }
        fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
            Some(&self.authenticator)
        }
        async fn put_blob(&self, _: &str, _: Bytes) -> Result<(), BackupError> {
            unreachable!()
        }
        async fn get_blob(&self, _: &str) -> Result<Bytes, BackupError> {
            unreachable!()
        }
        async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
            if key == graphql_orm_backup::REPOSITORY_ID_KEY {
                return Ok(StorageByteStream::from_bytes(Bytes::from(
                    uuid::Uuid::from_u128(1).to_string(),
                )));
            }
            let polled = Arc::clone(&self.polled);
            // 100 chunks of 10 bytes each = 1000 bytes, far above the 16-byte limit.
            let stream = futures_util::stream::unfold(0_usize, move |i| {
                let polled = Arc::clone(&polled);
                async move {
                    if i >= 100 {
                        return None;
                    }
                    polled.fetch_add(1, Ordering::SeqCst);
                    Some((Ok(Bytes::from_static(b"0123456789")), i + 1))
                }
            });
            Ok(StorageByteStream::new(Box::pin(stream)))
        }
        async fn blob_exists(&self, _: &str) -> Result<bool, BackupError> {
            Ok(true)
        }
        async fn list_blobs(&self, _: &str) -> Result<Vec<String>, BackupError> {
            Ok(Vec::new())
        }
        async fn delete_blob(&self, _: &str) -> Result<(), BackupError> {
            unreachable!()
        }
    }

    let snapshot_id = uuid::Uuid::from_u128(42);
    let authenticator =
        ManifestAuthenticator::new(ManifestKey::from_bytes(&[7; 32]).expect("test key"))
            .with_repository_identity(uuid::Uuid::from_u128(1));
    let mut manifest = BackupSnapshotManifest::builder(
        snapshot_id,
        BackupKind::Full,
        DatabaseBackupManifest {
            export_format: "jsonl".to_string(),
            compression: BackupCompression::None,
            row_count: 1,
            table_count: 1,
            tables: vec![TableBackupEntry {
                table_name: "items".to_string(),
                row_count: 1,
                content_key: format!("snapshots/{snapshot_id}/database/tables/items.jsonl.zst"),
                sha256_hex: "0".repeat(64),
            }],
            changes: vec![],
        },
    )
    .format_version(BACKUP_FORMAT_VERSION)
    .created_at(1_700_000_000)
    .app_id("app")
    .app_version("1.0.0")
    .graphql_orm_schema_version("1")
    .graphql_orm_schema_hash("hash")
    .database_backend("sqlite")
    .build();
    authenticate_manifest(&authenticator, &mut manifest).expect("seal manifest");

    let polled = Arc::new(AtomicUsize::new(0));
    let repo = OversizedPayloadRepo {
        polled: Arc::clone(&polled),
        authenticator,
        limit: BackupByteLimit::Bytes(16),
    };
    let options = VerificationOptions {
        lock_mode: RepositoryLockMode::AssumeNoConcurrentWriters,
        ..VerificationOptions::default()
    };

    let err = verify_object_checksums_with_options(&repo, &manifest, &options)
        .await
        .expect_err("oversized table payload must be rejected");
    assert!(
        matches!(err, BackupError::CapacityExceeded { limit_bytes: 16 }),
        "expected CapacityExceeded(16), got {err:?}"
    );
    assert!(
        polled.load(Ordering::SeqCst) <= 2,
        "must stop immediately at limit without draining all 100 chunks, polled={}",
        polled.load(Ordering::SeqCst)
    );

    polled.store(0, Ordering::SeqCst);
    let err = verify_manifest_and_objects_with_options(&repo, &manifest, &options)
        .await
        .expect_err("oversized table payload must be rejected by manifest verification");
    assert!(
        matches!(err, BackupError::CapacityExceeded { limit_bytes: 16 }),
        "expected CapacityExceeded(16), got {err:?}"
    );
    assert!(
        polled.load(Ordering::SeqCst) <= 2,
        "must stop immediately at limit, polled={}",
        polled.load(Ordering::SeqCst)
    );

    // Also verify incremental change-log payloads are bounded by buffered_bytes.
    let change_id = uuid::Uuid::from_u128(43);
    let mut change_manifest = BackupSnapshotManifest::builder(
        change_id,
        BackupKind::Incremental,
        DatabaseBackupManifest {
            export_format: "jsonl".to_string(),
            compression: BackupCompression::None,
            row_count: 1,
            table_count: 0,
            tables: Vec::new(),
            changes: vec![TableBackupEntry {
                table_name: "items".to_string(),
                row_count: 1,
                content_key: format!("snapshots/{change_id}/database/changes/items.jsonl.zst"),
                sha256_hex: "0".repeat(64),
            }],
        },
    )
    .format_version(BACKUP_FORMAT_VERSION)
    .parent_snapshot_id(Some(snapshot_id))
    .created_at(1_700_000_001)
    .app_id("app")
    .app_version("1.0.0")
    .graphql_orm_schema_version("1")
    .graphql_orm_schema_hash("hash")
    .database_backend("sqlite")
    .build();
    authenticate_manifest(&repo.authenticator, &mut change_manifest).expect("seal change manifest");
    polled.store(0, Ordering::SeqCst);
    let err = verify_manifest_and_objects_with_options(&repo, &change_manifest, &options)
        .await
        .expect_err("oversized change payload must be rejected");
    assert!(
        matches!(err, BackupError::CapacityExceeded { limit_bytes: 16 }),
        "expected CapacityExceeded(16) for change payload, got {err:?}"
    );
    assert!(
        polled.load(Ordering::SeqCst) <= 2,
        "change verification must stop immediately at limit, polled={}",
        polled.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn deduplicated_backup_object_source_stops_at_object_limit_without_draining() {
    use async_trait::async_trait;
    use graphql_orm_backup::{
        BackupCapacityLimitKind, BackupCapacityLimits, BackupChangeExport, BackupObjectIndex,
        BackupObjectRef, BackupRepository, BackupTableExportSink, BackupTableExportSource,
        FullBackupRequest, FullExportObjectCollector, GraphqlOrmBackupAdapter,
        GraphqlOrmBackupSchema, ManifestAuthenticator, ManifestKey, RestoreContext,
        StaticFullExportObjectCollector, bytes_sha256_hex, create_full_backup,
    };
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    struct CountingObjectIndex {
        object: BackupObjectRef,
        polled: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl BackupObjectIndex for CountingObjectIndex {
        async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(vec![self.object.clone()])
        }
        async fn start_full_export_object_collection(
            &self,
        ) -> Result<Box<dyn FullExportObjectCollector>, BackupError> {
            Ok(Box::new(StaticFullExportObjectCollector::new(vec![
                self.object.clone(),
            ])))
        }
        async fn list_objects_for_incremental_backup(
            &self,
            _: uuid::Uuid,
        ) -> Result<Vec<BackupObjectRef>, BackupError> {
            Ok(Vec::new())
        }
        async fn load_object(&self, _: &BackupObjectRef) -> Result<Bytes, BackupError> {
            unreachable!()
        }
        async fn load_object_stream(
            &self,
            _: &BackupObjectRef,
        ) -> Result<StorageByteStream, BackupError> {
            let polled = Arc::clone(&self.polled);
            let stream = futures_util::stream::unfold(0_usize, move |i| {
                let polled = Arc::clone(&polled);
                async move {
                    if i >= 100 {
                        return None;
                    }
                    polled.fetch_add(1, Ordering::SeqCst);
                    Some((Ok(Bytes::from_static(b"0123456789")), i + 1))
                }
            });
            Ok(StorageByteStream::new(Box::pin(stream)))
        }
    }

    struct EmptyDb;
    #[async_trait]
    impl GraphqlOrmBackupAdapter for EmptyDb {
        fn backup_metadata(
            &self,
        ) -> Result<std::collections::BTreeMap<String, String>, BackupError> {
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
                backend: "sqlite".into(),
                migration_version: "1".into(),
                schema_hash: "schema".into(),
            })
        }
        async fn export_full(
            &self,
            _sink: &mut dyn BackupTableExportSink,
        ) -> Result<(), BackupError> {
            Ok(())
        }
        async fn export_incremental(
            &self,
            _: uuid::Uuid,
        ) -> Result<Vec<BackupChangeExport>, BackupError> {
            Ok(Vec::new())
        }
        async fn restore_full(
            &self,
            _: GraphqlOrmBackupSchema,
            source: &mut dyn BackupTableExportSource,
            _: RestoreContext,
        ) -> Result<(), BackupError> {
            for name in source.table_names() {
                let _ = source.take_table(&name).await?;
            }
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

    struct DeduplicatingRepo {
        blobs: Mutex<std::collections::HashMap<String, Bytes>>,
        authenticator: ManifestAuthenticator,
        limits: BackupCapacityLimits,
    }

    #[async_trait]
    impl BackupRepository for DeduplicatingRepo {
        fn capacity_limits(&self) -> BackupCapacityLimits {
            self.limits
        }
        fn manifest_authenticator(&self) -> Option<&ManifestAuthenticator> {
            Some(&self.authenticator)
        }
        async fn put_blob(&self, key: &str, body: Bytes) -> Result<(), BackupError> {
            self.blobs
                .lock()
                .expect("blobs")
                .insert(key.to_string(), body);
            Ok(())
        }
        async fn put_blob_if_absent(&self, key: &str, body: Bytes) -> Result<bool, BackupError> {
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
            _: StorageByteStream,
        ) -> Result<bool, BackupError> {
            // Simulate existing deduplicated object without consuming the stream.
            Ok(!self.blobs.lock().expect("blobs").contains_key(key))
        }
        async fn get_blob(&self, key: &str) -> Result<Bytes, BackupError> {
            self.blobs
                .lock()
                .expect("blobs")
                .get(key)
                .cloned()
                .ok_or_else(|| BackupError::MissingBlob {
                    key: key.to_string(),
                })
        }
        async fn get_blob_stream(&self, key: &str) -> Result<StorageByteStream, BackupError> {
            Ok(StorageByteStream::from_bytes(self.get_blob(key).await?))
        }
        async fn blob_exists(&self, key: &str) -> Result<bool, BackupError> {
            Ok(self.blobs.lock().expect("blobs").contains_key(key))
        }
        async fn list_blobs(&self, _: &str) -> Result<Vec<String>, BackupError> {
            Ok(Vec::new())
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

    let existing_bytes = Bytes::from_static(b"0123456789abcdef");
    let sha = bytes_sha256_hex(&existing_bytes);
    let content_key = format!("objects/sha256/{}/{}/{}", &sha[..2], &sha[2..4], sha);
    let repo_id = uuid::Uuid::from_u128(1);
    let authenticator = ManifestAuthenticator::new(ManifestKey::from_bytes(&[7; 32]).expect("key"))
        .with_repository_identity(repo_id);
    let mut blobs = std::collections::HashMap::new();
    blobs.insert(
        graphql_orm_backup::REPOSITORY_ID_KEY.to_string(),
        Bytes::from(repo_id.to_string()),
    );
    blobs.insert(content_key, existing_bytes);
    let repo = DeduplicatingRepo {
        blobs: Mutex::new(blobs),
        authenticator,
        limits: BackupCapacityLimits {
            object_bytes: BackupByteLimit::Bytes(16),
            ..BackupCapacityLimits::default()
        },
    };
    let polled = Arc::new(AtomicUsize::new(0));
    let objects = CountingObjectIndex {
        object: BackupObjectRef {
            object_id: uuid::Uuid::from_u128(9),
            storage_key: "objects/huge.bin".to_string(),
            sha256_hex: sha,
            size_bytes: 16,
            mime_type: None,
        },
        polled: Arc::clone(&polled),
    };
    let req = FullBackupRequest {
        snapshot_id: uuid::Uuid::from_u128(10),
        created_at: 1_700_000_000,
        app_id: "app".into(),
        app_version: "1".into(),
    };

    let err = create_full_backup(&repo, &EmptyDb, &objects, req)
        .await
        .expect_err("oversized source stream must fail");
    assert!(
        matches!(
            err,
            BackupError::BackupCapacityExceeded {
                limit: BackupCapacityLimitKind::Object,
                limit_bytes: 16,
                ..
            }
        ),
        "expected BackupCapacityExceeded(Object, 16), got {err:?}"
    );
    assert!(
        polled.load(Ordering::SeqCst) <= 2,
        "hash_object_source must stop at limit without draining all 100 chunks, polled={}",
        polled.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn restore_object_sink_bounds_existing_blob_read_on_conflict() {
    use async_trait::async_trait;
    use graphql_orm_backup::{
        BackupObjectRef, BlobStoreRestoreObjectSink, RestoreKeyScope, RestoreObjectSink,
        bytes_sha256_hex,
    };
    use graphql_orm_storage::{
        BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
        StorageBackend, StorageError,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct HugeExistingStore {
        polled: Arc<AtomicUsize>,
        report_metadata_size: Option<u64>,
    }

    #[async_trait]
    impl BlobStore for HugeExistingStore {
        fn backend(&self) -> StorageBackend {
            StorageBackend::Local
        }
        async fn put_blob(
            &self,
            _: &str,
            _: StorageByteStream,
            _: BlobPutOptions,
        ) -> Result<BlobWriteOutcome, StorageError> {
            unreachable!()
        }
        async fn put_blob_if_not_exists(
            &self,
            _: &str,
            _: StorageByteStream,
            _: BlobPutOptions,
        ) -> Result<Option<BlobWriteOutcome>, StorageError> {
            // Simulate an already-existing live-store blob so conflict checks run.
            Ok(None)
        }
        async fn get_blob(&self, key: &str) -> Result<BlobBody, StorageError> {
            let polled = Arc::clone(&self.polled);
            let stream = futures_util::stream::unfold(0_usize, move |i| {
                let polled = Arc::clone(&polled);
                async move {
                    if i >= 100 {
                        return None;
                    }
                    polled.fetch_add(1, Ordering::SeqCst);
                    Some((Ok(Bytes::from_static(b"0123456789")), i + 1))
                }
            });
            Ok(BlobBody {
                key: key.to_string(),
                metadata: self.report_metadata_size.map(|size| BlobMetadata {
                    key: key.to_string(),
                    size_bytes: Some(size),
                    sha256_hex: None,
                    etag: None,
                    last_modified: None,
                }),
                body: StorageByteStream::new(Box::pin(stream)),
            })
        }
        async fn get_blob_range(
            &self,
            _: &str,
            _: std::ops::Range<u64>,
        ) -> Result<BlobBody, StorageError> {
            unreachable!()
        }
        async fn blob_exists(&self, _: &str) -> Result<bool, StorageError> {
            Ok(true)
        }
        async fn head_blob(&self, _: &str) -> Result<Option<BlobMetadata>, StorageError> {
            Ok(None)
        }
        async fn list_blobs_page(
            &self,
            _: &str,
            _: Option<String>,
            _: usize,
        ) -> Result<BlobListPage, StorageError> {
            unreachable!()
        }
        async fn copy_blob(&self, _: &str, _: &str) -> Result<(), StorageError> {
            unreachable!()
        }
        async fn delete_blob(&self, _: &str) -> Result<(), StorageError> {
            unreachable!()
        }
    }

    let expected_bytes = Bytes::from_static(b"expected");
    let object = BackupObjectRef {
        object_id: uuid::Uuid::from_u128(1),
        storage_key: "media/item.bin".to_string(),
        sha256_hex: bytes_sha256_hex(&expected_bytes),
        size_bytes: expected_bytes.len() as u64,
        mime_type: None,
    };

    // Case 1: no metadata size reported — must stop reading after crossing object.size_bytes.
    let polled = Arc::new(AtomicUsize::new(0));
    let sink = BlobStoreRestoreObjectSink::new(
        Arc::new(HugeExistingStore {
            polled: Arc::clone(&polled),
            report_metadata_size: None,
        }),
        RestoreKeyScope::entire_store(),
    );
    let err = sink
        .restore_object_stream(
            object.clone(),
            StorageByteStream::from_bytes(expected_bytes.clone()),
        )
        .await
        .expect_err("oversized existing blob must report conflict");
    assert!(matches!(err, BackupError::RestoreObjectConflict { .. }));
    assert!(
        polled.load(Ordering::SeqCst) <= 1,
        "must stop immediately when existing blob exceeds expected size, polled={}",
        polled.load(Ordering::SeqCst)
    );

    // Case 2: metadata declares mismatched size — must fail conflict with 0 chunks polled.
    let polled_meta = Arc::new(AtomicUsize::new(0));
    let sink_meta = BlobStoreRestoreObjectSink::new(
        Arc::new(HugeExistingStore {
            polled: Arc::clone(&polled_meta),
            report_metadata_size: Some(1_000_000),
        }),
        RestoreKeyScope::entire_store(),
    );
    let err = sink_meta
        .restore_object_stream(object, StorageByteStream::from_bytes(expected_bytes))
        .await
        .expect_err("metadata size mismatch must report conflict");
    assert!(matches!(err, BackupError::RestoreObjectConflict { .. }));
    assert_eq!(
        polled_meta.load(Ordering::SeqCst),
        0,
        "must reject declared size mismatch without reading body"
    );
}
