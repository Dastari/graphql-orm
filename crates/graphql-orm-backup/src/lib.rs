#![deny(missing_docs)]

//! Backup and restore orchestration primitives for `graphql-orm` applications.
//!
//! This crate coordinates database export/import adapters, stored object indexes,
//! backup repositories, snapshot manifests, verification, and restore planning.
//!
//! `graphql-orm-backup` does not own application authorization, scheduling,
//! cloud credentials, or primary object metadata. Applications provide small
//! adapter implementations and this crate handles repository layout, checksums,
//! compressed payloads, manifest chains, restore orchestration, compaction,
//! locking, and pruning.
//! [`BlobStoreBackupRepository`] adapts `graphql-orm-storage`
//! [`graphql_orm_storage::BlobStore`] implementations so local and cloud
//! provider code can be shared without routing backup keys through primary
//! object metadata.
//!
//! # Trust model
//!
//! The backup repository is untrusted storage. Every manifest is sealed with
//! HMAC-SHA256 under a host-held [`ManifestKey`] that travels with the
//! repository handle as a [`ManifestAuthenticator`] and is never written to the
//! repository. Every manifest read verifies the seal, binds the manifest to
//! its snapshot path and checks that each content key stays in its namespace.
//! Handles without an authenticator fail closed. [`restore_objects`] also
//! validates every live-store key before writing, and
//! [`BlobStoreRestoreObjectSink`] writes only inside a [`RestoreKeyScope`]
//! without overwriting.
//!
//! # Full Backup
//!
//! ```no_run
//! use graphql_orm_backup::{
//!     BackupObjectIndex, FullBackupRequest, GraphqlOrmBackupAdapter,
//!     BackupRepository, create_full_backup,
//! };
//! use uuid::Uuid;
//!
//! # async fn example(
//! #     repository: &dyn BackupRepository,
//! #     database: &dyn GraphqlOrmBackupAdapter,
//! #     objects: &dyn BackupObjectIndex,
//! # ) -> Result<(), graphql_orm_backup::BackupError> {
//! let result = create_full_backup(
//!     repository,
//!     database,
//!     objects,
//!     FullBackupRequest {
//!         snapshot_id: Uuid::new_v4(),
//!         created_at: 1_775_174_400,
//!         app_id: "example-app".to_string(),
//!         app_version: "0.1.0".to_string(),
//!     },
//! )
//! .await?;
//!
//! println!("created snapshot {}", result.manifest.snapshot_id);
//! # Ok(())
//! # }
//! ```
//!
//! # Restore
//!
//! ```no_run
//! use graphql_orm_backup::{
//!     BackupRepository, GraphqlOrmBackupAdapter, RestoreContext, restore_snapshot,
//! };
//! use uuid::Uuid;
//!
//! # async fn example(
//! #     repository: &dyn BackupRepository,
//! #     database: &dyn GraphqlOrmBackupAdapter,
//! #     snapshot_id: Uuid,
//! # ) -> Result<(), graphql_orm_backup::BackupError> {
//! restore_snapshot(
//!     repository,
//!     database,
//!     snapshot_id,
//!     RestoreContext::empty_database(),
//! )
//! .await?;
//! # Ok(())
//! # }
//! ```

mod authentication;
mod backup;
mod capacity;
mod compact;
mod database;
mod error;
#[cfg(feature = "local")]
mod local_repository;
mod lock;
mod manifest;
mod metadata;
mod object_index;
#[cfg(all(
    feature = "orm-sqlite",
    any(feature = "orm-postgres", feature = "orm-postgres-hybrid-tls")
))]
compile_error!("select only one graphql-orm-backup adapter feature: orm-sqlite or orm-postgres");

#[cfg(all(
    feature = "orm",
    not(all(
        feature = "orm-sqlite",
        any(feature = "orm-postgres", feature = "orm-postgres-hybrid-tls")
    ))
))]
mod orm;
mod payload;
mod planner;
mod prune;
mod repository;
mod restore;
mod verify;

pub use authentication::{
    LegacyManifestPolicy, MIN_MANIFEST_KEY_BYTES, ManifestAuthenticator, ManifestKey,
};
pub use backup::{
    BackupCancellation, BackupExecutionOptions, BackupSnapshotConfig, DATABASE_EXPORT_FORMAT,
    DEFAULT_OBJECT_CONCURRENCY, FullBackupRequest, FullBackupResult, IncrementalBackupRequest,
    IncrementalBackupResult, bytes_sha256_hex, create_full_backup, create_full_backup_with_config,
    create_full_backup_with_options, create_incremental_backup,
    create_incremental_backup_with_config, create_incremental_backup_with_options,
    database_changes_key, database_table_key, object_content_key, snapshot_manifest_key,
    write_manifest,
};
pub use capacity::{
    BackupByteLimit, BackupCapacityLimitKind, BackupCapacityLimits, collect_backup_stream,
};
pub use compact::{
    CompactChainRequest, CompactChainResult, compact_chain, compact_chain_with_options,
};
pub use database::{
    BackupChangeAction, BackupChangeExport, BackupRow, BackupTableExport, BackupTableExportSink,
    BackupTableExportSource, GraphqlOrmBackupAdapter, GraphqlOrmBackupSchema,
};
pub use error::BackupError;
#[cfg(feature = "orm")]
pub use graphql_orm::graphql::orm::ColumnBackupPolicy;
#[cfg(feature = "local")]
pub use local_repository::LocalBackupRepository;
pub use lock::{
    BreakRepositoryLockRequest, DEFAULT_LOCK_STALE_AFTER_SECONDS, MAX_LOCK_OWNER_LABEL_BYTES,
    REPOSITORY_LOCK_KEY, RepositoryLock, RepositoryLockMode, RepositoryLockOptions,
    RepositoryLockOwner, RepositoryLockStatus, break_repository_lock, read_repository_lock,
};
pub use manifest::{
    BACKUP_FORMAT_VERSION, BackupCompression, BackupKind, BackupSnapshotManifest,
    BackupSnapshotManifestBuilder, BackupTombstone, DatabaseBackupManifest,
    LEGACY_BACKUP_FORMAT_VERSION, ManifestMac, ManifestMacAlgorithm, ObjectBackupEntry,
    REPOSITORY_ID_KEY, TableBackupEntry, authenticate_manifest, compress_payload,
    decompress_payload, decompress_payload_with_limit, initialize_repository_identity,
    load_manifest, load_manifest_chain, manifest_checksum, set_manifest_checksum,
    validate_manifest_chain, validate_manifest_entries, verify_manifest_authenticity,
    verify_manifest_checksum,
};
pub use metadata::{
    MAX_MANIFEST_METADATA_ENTRIES, MAX_MANIFEST_METADATA_KEY_BYTES,
    MAX_MANIFEST_METADATA_TOTAL_BYTES, MAX_MANIFEST_METADATA_VALUE_BYTES,
    validate_manifest_metadata, validate_manifest_metadata_key, validate_manifest_metadata_value,
};
pub use object_index::{
    BackupObjectIndex, BackupObjectRef, FullExportObjectCollector, StaticFullExportObjectCollector,
};
#[cfg(all(
    feature = "orm",
    not(all(
        feature = "orm-sqlite",
        any(feature = "orm-postgres", feature = "orm-postgres-hybrid-tls")
    ))
))]
pub use orm::{OrmBackupAdapter, OrmBackupObjectIndex, OrmObjectIndexColumns};
pub use planner::{FullBackupPlan, plan_full_backup};
pub use prune::{
    DeleteSnapshotResult, DeletedSnapshotLog, KeepPolicy, PruneResult, SnapshotDeletionObserver,
    delete_snapshot, delete_snapshot_observed, prune, prune_observed,
};
pub use repository::{BackupRepository, BlobStoreBackupRepository};
pub use restore::{
    BlobStoreRestoreObjectSink, RestoreContext, RestoreFailurePhase, RestoreFailureProgress,
    RestoreKeyScope, RestoreMetadataValidator, RestoreMode, RestoreObjectSink,
    RestoreObjectVerification, RestoreObjectsConfig, RestoreOptions, RestoreResult,
    RestoreSnapshotConfig, ensure_empty_restore_target, restore_objects,
    restore_objects_with_config, restore_objects_with_options, restore_snapshot,
    restore_snapshot_with_config, restore_snapshot_with_options,
};
pub use verify::{
    VerificationOptions, verify_manifest_and_objects, verify_manifest_and_objects_with_options,
    verify_object_checksums, verify_object_checksums_with_options,
};
