//! Manifest encoding, checksums, and full-backup planning.

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm_backup::{
    BACKUP_FORMAT_VERSION, BackupChangeExport, BackupCompression, BackupError, BackupKind,
    BackupObjectIndex, BackupObjectRef, BackupSnapshotManifest, BackupTableExport, BackupTombstone,
    DatabaseBackupManifest, FullBackupPlan, GraphqlOrmBackupAdapter, GraphqlOrmBackupSchema,
    ObjectBackupEntry, RestoreContext, TableBackupEntry, bytes_sha256_hex,
    ensure_empty_restore_target, manifest_checksum, object_content_key, plan_full_backup,
    set_manifest_checksum, verify_manifest_checksum,
};
use uuid::Uuid;

#[test]
fn manifest_serializes_round_trips_and_verifies_checksum() {
    let mut manifest = sample_manifest();
    set_manifest_checksum(&mut manifest).expect("set checksum");

    let encoded = serde_json::to_string(&manifest).expect("serialize manifest");
    let decoded: BackupSnapshotManifest =
        serde_json::from_str(&encoded).expect("deserialize manifest");

    assert_eq!(decoded, manifest);
    verify_manifest_checksum(&decoded).expect("checksum verifies");
}

#[test]
fn manifest_checksum_is_stable_and_excludes_checksum_field() {
    let mut manifest = sample_manifest();
    let first = manifest_checksum(&manifest).expect("checksum");
    manifest.checksum = "ignored-by-canonical-checksum".to_string();
    let second = manifest_checksum(&manifest).expect("checksum");

    assert_eq!(first, second);
}

#[test]
fn legacy_manifest_without_metadata_matches_pinned_checksum_and_seal() {
    use graphql_orm_backup::{ManifestAuthenticator, ManifestKey, authenticate_manifest};

    // Fixed pre-metadata manifest JSON (no `"metadata"` field). Pinning both
    // its canonical SHA-256 checksum and its HMAC-SHA256 seal guards against
    // any accidental field reorder or encoding drift in `ChecksumManifestView`
    // that would break existing manifests.
    const LEGACY_JSON: &str = r#"{
        "format_version": 3,
        "snapshot_id": "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb",
        "parent_snapshot_id": null,
        "created_at": 1775174400,
        "app_id": "example-app",
        "app_version": "0.1.0",
        "graphql_orm_schema_version": "20260514000000",
        "graphql_orm_schema_hash": "schema-hash",
        "database_backend": "sqlite",
        "backup_kind": "Full",
        "database": {
            "export_format": "jsonl",
            "compression": "Zstd",
            "row_count": 1,
            "table_count": 1,
            "tables": [
                {
                    "table_name": "storage",
                    "row_count": 1,
                    "content_key": "snapshots/bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb/database/tables/storage.jsonl.zst",
                    "sha256_hex": "0000000000000000000000000000000000000000000000000000000000000000"
                }
            ],
            "changes": []
        },
        "objects": [],
        "tombstones": [],
        "checksum": ""
    }"#;

    let mut manifest: BackupSnapshotManifest =
        serde_json::from_str(LEGACY_JSON).expect("deserialize legacy manifest");
    assert!(manifest.metadata.is_empty());

    let authenticator = ManifestAuthenticator::new(
        ManifestKey::from_bytes(&[0x42; 32]).expect("fixed 32-byte test key"),
    )
    .with_repository_identity(Uuid::from_u128(0x0123_4567_89ab_cdef));
    authenticate_manifest(&authenticator, &mut manifest).expect("seal legacy manifest");

    assert_eq!(
        manifest.checksum,
        "dac0b97b714c4d739f7e0a056eb1ea9ec7a86addbe948f6c463a74ac11c4a78d"
    );
    assert_eq!(
        manifest.authentication.as_ref().expect("manifest seal").mac,
        "3b1cb68fc395a5ff2eb731c5b70877970994893019e23b87318c89f04d5dd5e8"
    );
    graphql_orm_backup::verify_manifest_authenticity(&authenticator, &manifest)
        .expect("pinned legacy seal verifies");
    let reencoded = serde_json::to_string(&manifest).expect("re-encode legacy manifest");
    assert!(
        !reencoded.contains("\"metadata\""),
        "re-encoded legacy manifest must omit empty metadata"
    );
}

#[test]
fn manifest_deserialization_defaults_missing_compression_to_none() {
    let json = r#"{
        "export_format": "jsonl",
        "row_count": 0,
        "table_count": 0,
        "tables": []
    }"#;

    let database: DatabaseBackupManifest =
        serde_json::from_str(json).expect("deserialize database manifest");

    assert_eq!(database.compression, BackupCompression::None);
}

#[test]
fn object_content_key_uses_sha256_shards() {
    let hash = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    assert_eq!(
        object_content_key(hash),
        "objects/sha256/ab/cd/abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
    );
}

#[test]
fn empty_database_restore_refuses_non_empty_target() {
    let context = RestoreContext::empty_database();
    let err = ensure_empty_restore_target(false, &context)
        .expect_err("non-empty target should be rejected");

    assert!(matches!(err, BackupError::RestoreTargetNotEmpty));
}

#[tokio::test]
async fn full_backup_planner_includes_database_and_objects() {
    let database = MockDatabase;
    let objects = MockObjectIndex;

    let plan = plan_full_backup(&database, &objects)
        .await
        .expect("plan full backup");

    assert_eq!(
        plan,
        FullBackupPlan {
            schema: GraphqlOrmBackupSchema {
                backend: "sqlite".to_string(),
                migration_version: "20260514000000".to_string(),
                schema_hash: "schema-hash".to_string(),
            },
            tables: vec![BackupTableExport {
                table_name: "storage".to_string(),
                rows: Vec::new(),
            }],
            objects: vec![BackupObjectRef {
                object_id: object_id(),
                storage_key: "originals/aa/bb/object.txt".to_string(),
                sha256_hex: bytes_sha256_hex(b"object"),
                size_bytes: 6,
                mime_type: Some("text/plain".to_string()),
            }],
        }
    );
}

fn sample_manifest() -> BackupSnapshotManifest {
    let table_bytes = b"{\"id\":\"1\"}\n";
    let object_bytes = b"object";
    let table_hash = bytes_sha256_hex(table_bytes);
    let object_hash = bytes_sha256_hex(object_bytes);

    BackupSnapshotManifest::builder(
        snapshot_id(),
        BackupKind::Full,
        DatabaseBackupManifest {
            export_format: "jsonl".to_string(),
            compression: BackupCompression::Zstd,
            row_count: 1,
            table_count: 1,
            tables: vec![TableBackupEntry {
                table_name: "storage".to_string(),
                row_count: 1,
                content_key: graphql_orm_backup::database_table_key(snapshot_id(), "storage"),
                sha256_hex: table_hash,
            }],
            changes: Vec::new(),
        },
    )
    .format_version(BACKUP_FORMAT_VERSION)
    .created_at(1_775_174_400)
    .app_id("example-app")
    .app_version("0.1.0")
    .graphql_orm_schema_version("20260514000000")
    .graphql_orm_schema_hash("schema-hash")
    .database_backend("sqlite")
    .objects(vec![ObjectBackupEntry {
        object_id: object_id(),
        storage_key: "originals/aa/bb/object.txt".to_string(),
        content_key: object_content_key(&object_hash),
        sha256_hex: object_hash,
        size_bytes: 6,
        mime_type: Some("text/plain".to_string()),
    }])
    .tombstones(vec![BackupTombstone {
        table_name: Some("storage".to_string()),
        primary_key: Some("deleted-row".to_string()),
        object_id: None,
        deleted_at: 1_775_174_401,
    }])
    .build()
}

fn snapshot_id() -> Uuid {
    Uuid::parse_str("bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb").expect("valid uuid")
}

fn object_id() -> Uuid {
    Uuid::parse_str("aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").expect("valid uuid")
}

struct MockDatabase;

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

    async fn export_full(
        &self,
        sink: &mut dyn graphql_orm_backup::BackupTableExportSink,
    ) -> Result<(), BackupError> {
        sink.write_table(BackupTableExport {
            table_name: "storage".to_string(),
            rows: Vec::new(),
        })
        .await
    }

    async fn export_incremental(
        &self,
        _parent_snapshot_id: Uuid,
    ) -> Result<Vec<BackupChangeExport>, BackupError> {
        Err(BackupError::UnsupportedOperation {
            operation: "mock incremental export".to_string(),
        })
    }

    async fn restore_full(
        &self,
        _backup_schema: GraphqlOrmBackupSchema,
        source: &mut dyn graphql_orm_backup::BackupTableExportSource,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        for name in source.table_names() {
            let _ = source.take_table(&name).await?;
        }
        Ok(())
    }

    async fn restore_incremental(
        &self,
        _changes: Vec<BackupChangeExport>,
        _context: RestoreContext,
    ) -> Result<(), BackupError> {
        Err(BackupError::UnsupportedOperation {
            operation: "mock incremental restore".to_string(),
        })
    }
}

struct MockObjectIndex;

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
        Ok(vec![BackupObjectRef {
            object_id: object_id(),
            storage_key: "originals/aa/bb/object.txt".to_string(),
            sha256_hex: bytes_sha256_hex(b"object"),
            size_bytes: 6,
            mime_type: Some("text/plain".to_string()),
        }])
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Err(BackupError::UnsupportedOperation {
            operation: "mock incremental object list".to_string(),
        })
    }

    async fn load_object(&self, _object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        Ok(Bytes::from_static(b"object"))
    }
}

#[test]
fn manifest_metadata_round_trips_and_is_covered_by_checksum_and_seal() {
    use std::collections::BTreeMap;

    use graphql_orm_backup::{
        MAX_MANIFEST_METADATA_ENTRIES, MAX_MANIFEST_METADATA_KEY_BYTES,
        MAX_MANIFEST_METADATA_TOTAL_BYTES, MAX_MANIFEST_METADATA_VALUE_BYTES,
        ManifestAuthenticator, ManifestKey, authenticate_manifest, validate_manifest_metadata,
        verify_manifest_authenticity,
    };

    let authenticator = ManifestAuthenticator::new(
        ManifestKey::from_bytes(&[0x5a; 32]).expect("valid manifest key"),
    )
    .with_repository_identity(Uuid::new_v4());

    // Empty metadata omits the JSON key and preserves exact historical checksums.
    let mut empty = sample_manifest();
    authenticate_manifest(&authenticator, &mut empty).expect("empty metadata seals");
    let empty_json = serde_json::to_string(&empty).expect("serialize empty manifest");
    assert!(!empty_json.contains("\"metadata\""));
    let decoded_empty: BackupSnapshotManifest =
        serde_json::from_str(&empty_json).expect("deserialize legacy manifest without metadata");
    assert!(decoded_empty.metadata.is_empty());
    verify_manifest_authenticity(&authenticator, &decoded_empty)
        .expect("manifest without metadata verifies");

    // Non-empty metadata is serialized, covered by checksum + HMAC, and detects tampering.
    let mut with_meta = sample_manifest();
    with_meta.metadata.insert(
        "com.example.module/schema-identity".to_string(),
        r#"{"version":"0.85.0"}"#.to_string(),
    );
    authenticate_manifest(&authenticator, &mut with_meta).expect("metadata seals");
    assert_ne!(with_meta.checksum, empty.checksum);
    let meta_json = serde_json::to_string(&with_meta).expect("serialize manifest with metadata");
    let decoded_meta: BackupSnapshotManifest =
        serde_json::from_str(&meta_json).expect("deserialize manifest with metadata");
    assert_eq!(decoded_meta, with_meta);
    verify_manifest_authenticity(&authenticator, &decoded_meta)
        .expect("manifest with metadata verifies");

    let mut stripped = decoded_meta.clone();
    stripped.metadata.clear();
    assert!(matches!(
        verify_manifest_authenticity(&authenticator, &stripped),
        Err(BackupError::ChecksumMismatch { .. })
    ));

    let mut altered = decoded_meta.clone();
    altered.metadata.insert(
        "com.example.module/schema-identity".to_string(),
        r#"{"version":"0.84.0"}"#.to_string(),
    );
    assert!(matches!(
        verify_manifest_authenticity(&authenticator, &altered),
        Err(BackupError::ChecksumMismatch { .. })
    ));

    // Reject duplicate keys during untrusted JSON deserialization.
    let dup_json = meta_json.replace(
        r#""com.example.module/schema-identity":"{\"version\":\"0.85.0\"}""#,
        r#""com.example.module/schema-identity":"{\"version\":\"0.85.0\"}","com.example.module/schema-identity":"{\"version\":\"0.84.0\"}""#,
    );
    assert!(
        serde_json::from_str::<BackupSnapshotManifest>(&dup_json).is_err(),
        "duplicate metadata keys must fail deserialization"
    );

    // Key, value, entry-count, and aggregate byte bounds fail closed.
    for bad_key in [
        "",
        "bare",
        "single/name",
        "/name",
        "com.example/",
        "com.example/a/b",
        "Com.Example/name",
        "com..example/name",
        "com.example/bad..name",
        "com.example/-bad",
        "com.example/bad-",
        "com.example/has space",
        &format!(
            "com.example/{}",
            "a".repeat(MAX_MANIFEST_METADATA_KEY_BYTES)
        ),
    ] {
        let mut map = BTreeMap::new();
        map.insert(bad_key.to_string(), "ok".to_string());
        assert!(
            matches!(
                validate_manifest_metadata(&map),
                Err(BackupError::InvalidManifestMetadata { .. })
            ),
            "bad key {bad_key:?} must be rejected"
        );
    }

    for bad_val in [
        "line\nbreak".to_string(),
        "has\0nul".to_string(),
        "sep\u{2028}char".to_string(),
        "x".repeat(MAX_MANIFEST_METADATA_VALUE_BYTES + 1),
    ] {
        let mut map = BTreeMap::new();
        map.insert("com.example/key".to_string(), bad_val);
        assert!(matches!(
            validate_manifest_metadata(&map),
            Err(BackupError::InvalidManifestMetadata { .. })
        ));
    }

    let mut too_many = BTreeMap::new();
    for index in 0..=MAX_MANIFEST_METADATA_ENTRIES {
        too_many.insert(format!("com.example/k{index}"), "v".to_string());
    }
    assert!(matches!(
        validate_manifest_metadata(&too_many),
        Err(BackupError::InvalidManifestMetadata { .. })
    ));

    let mut too_large_total = BTreeMap::new();
    let chunk = "v".repeat(MAX_MANIFEST_METADATA_VALUE_BYTES);
    for index in 0..5 {
        too_large_total.insert(format!("com.example/chunk{index}"), chunk.clone());
    }
    assert!(
        too_large_total.values().map(String::len).sum::<usize>()
            > MAX_MANIFEST_METADATA_TOTAL_BYTES
    );
    assert!(matches!(
        validate_manifest_metadata(&too_large_total),
        Err(BackupError::InvalidManifestMetadata { .. })
    ));

    // Explicit empty `"metadata": {}` must be rejected during deserialization so
    // sealed legacy manifests cannot have an empty object injected undetected.
    let mut legacy = sample_manifest();
    set_manifest_checksum(&mut legacy).expect("set checksum");
    let mut legacy_json: serde_json::Value =
        serde_json::to_value(&legacy).expect("serialize legacy manifest");
    assert!(
        legacy_json.get("metadata").is_none(),
        "empty metadata must be omitted when serializing"
    );
    legacy_json["metadata"] = serde_json::json!({});
    let raw_with_empty = serde_json::to_vec(&legacy_json).expect("encode json");
    let err = serde_json::from_slice::<BackupSnapshotManifest>(&raw_with_empty)
        .expect_err("explicit empty metadata object must be rejected");
    assert!(
        err.to_string()
            .contains("explicit empty manifest metadata object"),
        "unexpected error: {err}"
    );
}
