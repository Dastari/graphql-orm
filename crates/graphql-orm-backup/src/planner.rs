use async_trait::async_trait;

use crate::{
    BackupError, BackupObjectIndex, BackupObjectRef, BackupTableExport, BackupTableExportSink,
    FullExportObjectCollector, GraphqlOrmBackupAdapter, GraphqlOrmBackupSchema,
};

/// Database rows, schema, and referenced objects collected for a full snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct FullBackupPlan {
    /// Source schema and compatibility identity for the snapshot manifest.
    pub schema: GraphqlOrmBackupSchema,
    /// Exported rows grouped by table.
    pub tables: Vec<BackupTableExport>,
    /// Live object references derived from the exported rows.
    pub objects: Vec<BackupObjectRef>,
}

struct CollectingPlanSink<'a> {
    tables: Vec<BackupTableExport>,
    collector: &'a mut dyn FullExportObjectCollector,
}

#[async_trait]
impl BackupTableExportSink for CollectingPlanSink<'_> {
    async fn write_table(&mut self, table: BackupTableExport) -> Result<(), BackupError> {
        self.collector.visit_table(&table).await?;
        self.tables.push(table);
        Ok(())
    }
}

/// Collects a full table snapshot in memory and derives its object refs from
/// those rows.
///
/// This helper buffers every exported table into [`FullBackupPlan::tables`] for
/// inspection or testing. [`crate::create_full_backup`] streams one table at a
/// time directly to the repository instead of buffering the full plan.
///
/// # Errors
///
/// Returns [`BackupError`] if schema export, full row export, or snapshot-based
/// object reference derivation fails.
pub async fn plan_full_backup(
    database: &dyn GraphqlOrmBackupAdapter,
    objects: &dyn BackupObjectIndex,
) -> Result<FullBackupPlan, BackupError> {
    database.ensure_backup_restore_allowed()?;
    objects.ensure_backup_allowed()?;
    let schema = database.schema_snapshot().await?;
    let mut collector = objects.start_full_export_object_collection().await?;
    let mut sink = CollectingPlanSink {
        tables: Vec::new(),
        collector: collector.as_mut(),
    };
    database.export_full(&mut sink).await?;
    let tables = sink.tables;
    schema.ensure_canonical_identity_unchanged(database).await?;
    let objects = collector.finish().await?;

    Ok(FullBackupPlan {
        schema,
        tables,
        objects,
    })
}
