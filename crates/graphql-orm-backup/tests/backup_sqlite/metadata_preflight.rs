//! SQLite ORM adapter tests for manifest metadata recording and pre-import refusal.

#![cfg(not(windows))]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm::graphql::orm::{ApplyOptions, Entity};
use graphql_orm::prelude::{Database, GraphQLSchemaEntity, SqliteBackend};
use graphql_orm_backup::{
    BackupChangeExport, BackupError, BackupObjectIndex, BackupObjectRef, FullBackupRequest,
    FullExportObjectCollector, LocalBackupRepository, ManifestAuthenticator, ManifestKey,
    OrmBackupAdapter, RestoreContext, RestoreFailurePhase, RestoreMetadataValidator,
    StaticFullExportObjectCollector, create_full_backup, restore_snapshot,
};
use tempfile::TempDir;
use uuid::Uuid;

#[derive(Clone, Debug, GraphQLSchemaEntity)]
#[graphql_entity(table = "metadata_preflight_notes", plural = "MetadataPreflightNotes")]
#[allow(dead_code)]
struct MetadataPreflightNote {
    #[primary_key]
    id: Uuid,
    title: String,
}

struct EmptyObjectIndex;

#[async_trait]
impl BackupObjectIndex for EmptyObjectIndex {
    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn FullExportObjectCollector>, BackupError> {
        Ok(Box::new(StaticFullExportObjectCollector::empty()))
    }

    async fn list_objects_for_incremental_backup(
        &self,
        _since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn objects_from_incremental_export(
        &self,
        _parent_snapshot_id: Uuid,
        _changes: &[BackupChangeExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }

    async fn load_object(&self, object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        Err(BackupError::MissingBlob {
            key: object.storage_key.clone(),
        })
    }
}

struct ExactMetadataValidator {
    key: &'static str,
    expected: &'static str,
}

impl RestoreMetadataValidator for ExactMetadataValidator {
    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError> {
        match metadata.get(self.key).map(String::as_str) {
            Some(value) if value == self.expected => Ok(()),
            Some(_) => Err(BackupError::restore_metadata_rejected(
                self.key,
                "metadata version is newer than running build",
            )),
            None => Ok(()),
        }
    }
}

async fn migrated_sqlite() -> Arc<Database<SqliteBackend>> {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("open in-memory SQLite");
    let entities = [MetadataPreflightNote::metadata()];
    let plan = db
        .schema()
        .plan_migration_to_entities("meta-v1", "metadata preflight test", &entities)
        .await
        .expect("plan migration");
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("apply migration");
    Arc::new(db)
}

#[tokio::test]
async fn orm_backup_adapter_records_metadata_and_refuses_incompatible_restore_with_zero_rows() {
    const META_KEY: &str = "com.example.module/schema-identity";

    let source_db = migrated_sqlite().await;
    let note_id = Uuid::new_v4();
    graphql_orm::sqlx::query("INSERT INTO metadata_preflight_notes (id, title) VALUES (?, ?)")
        .bind(note_id.to_string())
        .bind("seeded-before-backup")
        .execute(source_db.pool())
        .await
        .expect("seed source row");

    let temp = TempDir::new().expect("owned repository");
    let authenticator =
        ManifestAuthenticator::new(ManifestKey::from_bytes(&[0x42; 32]).expect("key"))
            .with_repository_identity(Uuid::new_v4());
    let repository =
        LocalBackupRepository::new(temp.path()).with_manifest_authenticator(authenticator);

    let source_adapter = OrmBackupAdapter::new(
        Arc::clone(&source_db),
        vec![MetadataPreflightNote::metadata()],
    )
    .with_backup_metadata_entry(META_KEY, "0.86.0");

    let snapshot_id = Uuid::new_v4();
    let created = create_full_backup(
        &repository,
        &source_adapter,
        &EmptyObjectIndex,
        FullBackupRequest {
            snapshot_id,
            created_at: 1_775_174_400,
            app_id: "example-app".to_string(),
            app_version: "1.0.0".to_string(),
        },
    )
    .await
    .expect("create backup with adapter metadata");
    assert_eq!(
        created.manifest.metadata.get(META_KEY).map(String::as_str),
        Some("0.86.0")
    );

    // Refused metadata leaves the SQLite target completely untouched (0 rows).
    let refused_db = migrated_sqlite().await;
    let refused_adapter = OrmBackupAdapter::new(
        Arc::clone(&refused_db),
        vec![MetadataPreflightNote::metadata()],
    )
    .with_restore_metadata_validator(Arc::new(ExactMetadataValidator {
        key: META_KEY,
        expected: "0.85.0",
    }));
    let err = restore_snapshot(
        &repository,
        &refused_adapter,
        snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("incompatible metadata must be refused before import");
    assert!(err.is_restore_metadata_rejected());
    assert!(matches!(
        err,
        BackupError::RestoreStageFailed { ref progress, .. }
            if progress.phase == RestoreFailurePhase::Validation
                && progress.completed_manifest_ids.is_empty()
                && !progress.target_may_have_changed()
    ));
    let count: (i64,) =
        graphql_orm::sqlx::query_as("SELECT COUNT(*) FROM metadata_preflight_notes")
            .fetch_one(refused_db.pool())
            .await
            .expect("count target rows");
    assert_eq!(count.0, 0, "refused restore must import zero rows");

    // Compatible validator admits restore and imports the row.
    let admitted_db = migrated_sqlite().await;
    let admitted_adapter = OrmBackupAdapter::new(
        Arc::clone(&admitted_db),
        vec![MetadataPreflightNote::metadata()],
    )
    .with_restore_metadata_validator(Arc::new(ExactMetadataValidator {
        key: META_KEY,
        expected: "0.86.0",
    }));
    let restored = restore_snapshot(
        &repository,
        &admitted_adapter,
        snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect("compatible metadata restores");
    assert_eq!(restored.full_row_count, 1);
    let restored_note: (String,) =
        graphql_orm::sqlx::query_as("SELECT title FROM metadata_preflight_notes WHERE id = ?")
            .bind(note_id.to_string())
            .fetch_one(admitted_db.pool())
            .await
            .expect("read restored row");
    assert_eq!(restored_note.0, "seeded-before-backup");
}
