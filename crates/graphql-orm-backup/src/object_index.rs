use async_trait::async_trait;
use bytes::Bytes;
use uuid::Uuid;

use graphql_orm_storage::StorageByteStream;

use crate::{BackupByteLimit, BackupError};

/// Per-table collector used during a streaming full backup to derive
/// [`BackupObjectRef`] entries from exported tables without buffering every
/// table in memory at once.
#[async_trait]
pub trait FullExportObjectCollector: Send {
    /// Inspects one exported table as it is streamed out of the consistent
    /// database snapshot. Implementations must not query a live database here.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the exported rows cannot establish valid
    /// object references or recorded digests.
    async fn visit_table(&mut self, table: &crate::BackupTableExport) -> Result<(), BackupError>;

    /// Finalizes and returns all object references derived from the streamed
    /// full export.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if required object metadata tables were absent
    /// from the export or object derivation fails.
    async fn finish(self: Box<Self>) -> Result<Vec<BackupObjectRef>, BackupError>;
}

/// [`FullExportObjectCollector`] for objectless or externally frozen object
/// indexes that return a fixed set of [`BackupObjectRef`] entries independent
/// of streamed table rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StaticFullExportObjectCollector {
    objects: Vec<BackupObjectRef>,
}

impl StaticFullExportObjectCollector {
    /// Creates a collector returning a fixed set of object references.
    #[must_use]
    pub fn new(objects: Vec<BackupObjectRef>) -> Self {
        Self { objects }
    }

    /// Creates a collector returning no object references.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            objects: Vec::new(),
        }
    }
}

#[async_trait]
impl FullExportObjectCollector for StaticFullExportObjectCollector {
    async fn visit_table(&mut self, _table: &crate::BackupTableExport) -> Result<(), BackupError> {
        Ok(())
    }

    async fn finish(self: Box<Self>) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(self.objects)
    }
}

#[async_trait]
/// Application object lookup contract used by backup operations.
pub trait BackupObjectIndex: Send + Sync {
    /// Check whether backup may use this index before accessing it or the
    /// repository. Implementations must perform this check without I/O.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the index is configured to disallow backup.
    fn ensure_backup_allowed(&self) -> Result<(), BackupError> {
        Ok(())
    }

    /// Limit checked after the buffered loader returns; provider allocation already exists.
    fn buffered_byte_limit(&self) -> BackupByteLimit {
        BackupByteLimit::default()
    }
    /// Starts a per-table collector that derives the full object set from the
    /// tables streamed out of the consistent database snapshot.
    ///
    /// Implementations must not query a live database while collecting tables.
    /// The default fails closed; objectless or externally frozen indexes must
    /// opt in explicitly (for example with [`StaticFullExportObjectCollector`]).
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::UnsupportedOperation`] by default, or an error if
    /// the index cannot initialize full-export object derivation.
    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn FullExportObjectCollector>, BackupError> {
        self.ensure_backup_allowed()?;
        Err(BackupError::UnsupportedOperation {
            operation: "object index must derive references from the full database export".into(),
        })
    }

    /// Lists all objects referenced by a full backup.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the object index cannot be queried.
    async fn list_objects_for_full_backup(&self) -> Result<Vec<BackupObjectRef>, BackupError>;

    /// Derives new/changed object references solely from the exact incremental
    /// change export. Do not query live metadata or recompute a missing digest
    /// from current bytes. The export must contain enough metadata to identify
    /// every new/changed reference and its recorded checksum. Objectless or
    /// externally frozen indexes must explicitly opt in with their fixed set.
    ///
    /// # Errors
    /// Returns [`BackupError::UnsupportedOperation`] by default, or an error if
    /// the export cannot establish a complete object set and recorded digests.
    async fn objects_from_incremental_export(
        &self,
        _parent_snapshot_id: Uuid,
        _changes: &[crate::BackupChangeExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        self.ensure_backup_allowed()?;
        Err(BackupError::UnsupportedOperation {
            operation: "object index must derive references from the incremental database export"
                .into(),
        })
    }

    /// Legacy live listing API; incremental backup no longer calls this method.
    /// Lists objects newly referenced or changed since a parent snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the object index cannot be queried or
    /// incremental discovery is unavailable.
    async fn list_objects_for_incremental_backup(
        &self,
        since_snapshot_id: Uuid,
    ) -> Result<Vec<BackupObjectRef>, BackupError>;

    /// Loads the bytes for an object reference.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError`] if the object bytes cannot be loaded.
    async fn load_object(&self, object: &BackupObjectRef) -> Result<Bytes, BackupError>;

    /// Loads an object's bytes as a stream.
    ///
    /// Existing indexes remain compatible through the buffered default.
    /// Implementations backed by a streaming object store should override this
    /// method to avoid compatibility buffering. The default checks declared size
    /// before loading and actual size afterward; it cannot undo provider allocation.
    async fn load_object_stream(
        &self,
        object: &BackupObjectRef,
    ) -> Result<StorageByteStream, BackupError> {
        self.buffered_byte_limit().check(object.size_bytes)?;
        let bytes = self.load_object(object).await?;
        self.buffered_byte_limit().check(bytes.len() as u64)?;
        Ok(StorageByteStream::from_bytes(bytes))
    }
}

/// Object metadata returned by an application object index.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackupObjectRef {
    /// Application object id.
    pub object_id: Uuid,
    /// Original application storage key.
    pub storage_key: String,
    /// Expected SHA-256 checksum of the object bytes.
    pub sha256_hex: String,
    /// Object size in bytes.
    pub size_bytes: u64,
    /// Optional MIME type.
    pub mime_type: Option<String>,
}
