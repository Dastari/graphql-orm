use std::{future::Future, pin::Pin};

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
    failure_detail: Option<String>,
}

impl CollectingPlanSink<'_> {
    async fn write_table_inner(&mut self, table: BackupTableExport) -> Result<(), BackupError> {
        self.collector.visit_table(&table).await?;
        self.tables.push(table);
        Ok(())
    }
}

impl BackupTableExportSink for CollectingPlanSink<'_> {
    fn write_table<'life0, 'async_trait>(
        &'life0 mut self,
        table: BackupTableExport,
    ) -> Pin<Box<dyn Future<Output = Result<(), BackupError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        if let Some(detail) = &self.failure_detail {
            let message = format!(
                "table export sink already failed and cannot accept further tables: {detail}"
            );
            return Box::pin(async move { Err(BackupError::Database { message }) });
        }
        // Pre-latch a cancellation sentinel before returning the future so
        // dropping the future (even before its first poll) or unwinding leaves
        // the sink poisoned. Only a completed `Ok(())` write clears it; an
        // `Err` replaces it with the underlying error detail.
        self.failure_detail = Some(format!(
            "table '{}' write future was cancelled or dropped before completion",
            table.table_name
        ));
        Box::pin(async move {
            let result = self.write_table_inner(table).await;
            match &result {
                Ok(()) => self.failure_detail = None,
                Err(err) => self.failure_detail = Some(err.to_string()),
            }
            result
        })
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
        failure_detail: None,
    };
    database.export_full(&mut sink).await?;
    let CollectingPlanSink {
        tables,
        failure_detail,
        ..
    } = sink;
    if let Some(detail) = failure_detail {
        return Err(BackupError::Database {
            message: format!("export_full returned Ok after table sink failed: {detail}"),
        });
    }
    schema.ensure_canonical_identity_unchanged(database).await?;
    let objects = collector.finish().await?;

    Ok(FullBackupPlan {
        schema,
        tables,
        objects,
    })
}
