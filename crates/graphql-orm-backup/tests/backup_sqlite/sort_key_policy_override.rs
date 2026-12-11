//! Regression tests ensuring adapter-level column backup policy overrides
//! (`Exclude` and `Redact`) automatically exclude companion sort-key shadow
//! columns so normalized key bytes are never leaked into backups.

#![cfg(all(feature = "orm-sqlite", not(windows)))]

use std::sync::Arc;

use graphql_orm::graphql::orm::{
    ApplyOptions, ColumnBackupPolicy, Entity, IpAddrSortNormalizer, SchemaPolicy,
    SortKeyRebuildOptions,
};
use graphql_orm::prelude::*;
use graphql_orm_backup::{
    BackupError, BackupTableExport, GraphqlOrmBackupAdapter, OrmBackupAdapter, RestoreContext,
};

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(table = "backup_override_devices", backend = "sqlite", policy = "open")]
struct BackupOverrideDevice {
    #[primary_key]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    ip_address: Option<String>,
    #[sortable]
    #[graphql_orm(
        sort_normalizer = IpAddrSortNormalizer,
        sort_column = "custom_alt_ip_key"
    )]
    alt_ip: Option<String>,
}

async fn setup_db() -> Arc<graphql_orm::db::Database<graphql_orm::SqliteBackend>> {
    let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect sqlite memory pool");
    let db = graphql_orm::db::Database::builder(pool)
        .schema_policy(SchemaPolicy::Managed)
        .build();
    let plan = db
        .schema()
        .plan_migration_to_entities(
            "v1_sort_override",
            "test migration",
            &[BackupOverrideDevice::metadata()],
        )
        .await
        .expect("plan migration");
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("apply migration");
    Arc::new(db)
}

#[tokio::test]
async fn adapter_exclude_and_redact_overrides_propagate_exclude_to_sort_key_shadows() {
    let source = setup_db().await;
    BackupOverrideDevice::insert(
        source.as_ref(),
        CreateBackupOverrideDeviceInput {
            ip_address: Some("192.0.2.42".to_string()),
            alt_ip: Some("unparseable-secret-token".to_string()),
        },
    )
    .await
    .expect("insert device");

    // Baseline: without overrides, both source and shadow columns are Include.
    let base_adapter =
        OrmBackupAdapter::new(source.clone(), vec![BackupOverrideDevice::metadata()]);
    let base_snapshot = base_adapter
        .current_schema_snapshot()
        .await
        .expect("base snapshot");
    let mut base_exports: Vec<BackupTableExport> = Vec::new();
    base_adapter
        .export_full(&mut base_exports)
        .await
        .expect("base export");
    assert_eq!(base_exports.len(), 1);
    assert!(
        base_exports[0].rows[0]
            .values
            .contains_key("ip_address__sort")
    );
    assert!(
        base_exports[0].rows[0]
            .values
            .contains_key("custom_alt_ip_key")
    );

    // 1. Exclude override on both source columns must automatically exclude both shadow columns.
    let exclude_adapter =
        OrmBackupAdapter::new(source.clone(), vec![BackupOverrideDevice::metadata()])
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address",
                ColumnBackupPolicy::Exclude,
            )
            .with_column_backup_policy(
                "backup_override_devices",
                "alt_ip",
                ColumnBackupPolicy::Exclude,
            );
    let exclude_snapshot = exclude_adapter
        .current_schema_snapshot()
        .await
        .expect("exclude snapshot");
    assert_ne!(base_snapshot.schema_hash, exclude_snapshot.schema_hash);
    for col in [
        "ip_address",
        "ip_address__sort",
        "alt_ip",
        "custom_alt_ip_key",
    ] {
        let policy = exclude_snapshot.entities[0]
            .columns
            .iter()
            .find(|c| c.column_name == col)
            .unwrap_or_else(|| panic!("missing column {col}"))
            .backup_policy;
        assert_eq!(
            policy,
            ColumnBackupPolicy::Exclude,
            "column {col} must be Exclude"
        );
    }
    let mut exclude_exports: Vec<BackupTableExport> = Vec::new();
    exclude_adapter
        .export_full(&mut exclude_exports)
        .await
        .expect("exclude export");
    let exclude_values = &exclude_exports[0].rows[0].values;
    assert!(!exclude_values.contains_key("ip_address"));
    assert!(
        !exclude_values.contains_key("ip_address__sort"),
        "default shadow column leaked into excluded backup: {exclude_values:?}"
    );
    assert!(!exclude_values.contains_key("alt_ip"));
    assert!(
        !exclude_values.contains_key("custom_alt_ip_key"),
        "custom shadow column leaked into excluded backup: {exclude_values:?}"
    );

    // Full restore of the excluded backup succeeds and keeps source & shadow aligned (both NULL).
    let exclude_dest = setup_db().await;
    let exclude_dest_adapter =
        OrmBackupAdapter::new(exclude_dest.clone(), vec![BackupOverrideDevice::metadata()])
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address",
                ColumnBackupPolicy::Exclude,
            )
            .with_column_backup_policy(
                "backup_override_devices",
                "alt_ip",
                ColumnBackupPolicy::Exclude,
            );
    let exclude_backup_schema = exclude_adapter
        .schema_snapshot()
        .await
        .expect("exclude backup schema");
    exclude_dest_adapter
        .restore_full(
            exclude_backup_schema,
            &mut exclude_exports,
            RestoreContext::empty_database(),
        )
        .await
        .expect("restore excluded backup");
    let exclude_rows = BackupOverrideDevice::find_all(exclude_dest.as_ref())
        .await
        .expect("find restored excluded rows");
    assert_eq!(exclude_rows.len(), 1);
    assert_eq!(exclude_rows[0].ip_address, None);
    assert_eq!(exclude_rows[0].alt_ip, None);
    let exclude_verify = exclude_dest
        .verify_sort_keys::<BackupOverrideDevice>()
        .await
        .expect("verify excluded sort keys");
    assert_eq!(exclude_verify.scanned, 1);
    assert_eq!(exclude_verify.mismatched, 0);

    // 2. Redact override on both source columns must automatically exclude both shadow columns.
    let redact_adapter =
        OrmBackupAdapter::new(source.clone(), vec![BackupOverrideDevice::metadata()])
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address",
                ColumnBackupPolicy::Redact,
            )
            .with_column_backup_policy(
                "backup_override_devices",
                "alt_ip",
                ColumnBackupPolicy::Redact,
            );
    let redact_snapshot = redact_adapter
        .current_schema_snapshot()
        .await
        .expect("redact snapshot");
    assert_ne!(base_snapshot.schema_hash, redact_snapshot.schema_hash);
    for (col, expected) in [
        ("ip_address", ColumnBackupPolicy::Redact),
        ("ip_address__sort", ColumnBackupPolicy::Exclude),
        ("alt_ip", ColumnBackupPolicy::Redact),
        ("custom_alt_ip_key", ColumnBackupPolicy::Exclude),
    ] {
        let policy = redact_snapshot.entities[0]
            .columns
            .iter()
            .find(|c| c.column_name == col)
            .unwrap_or_else(|| panic!("missing column {col}"))
            .backup_policy;
        assert_eq!(policy, expected, "unexpected policy for {col}");
    }
    let mut redact_exports: Vec<BackupTableExport> = Vec::new();
    redact_adapter
        .export_full(&mut redact_exports)
        .await
        .expect("redact export");
    let redact_values = &redact_exports[0].rows[0].values;
    assert!(redact_values.contains_key("ip_address"));
    assert!(redact_values.contains_key("alt_ip"));
    assert!(
        !redact_values.contains_key("ip_address__sort"),
        "default shadow column leaked into redacted backup: {redact_values:?}"
    );
    assert!(
        !redact_values.contains_key("custom_alt_ip_key"),
        "custom shadow column leaked into redacted backup: {redact_values:?}"
    );

    // Restore of redacted backup leaves shadows NULL until rebuild_sort_keys runs.
    let redact_dest = setup_db().await;
    let redact_dest_adapter =
        OrmBackupAdapter::new(redact_dest.clone(), vec![BackupOverrideDevice::metadata()])
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address",
                ColumnBackupPolicy::Redact,
            )
            .with_column_backup_policy(
                "backup_override_devices",
                "alt_ip",
                ColumnBackupPolicy::Redact,
            );
    let redact_backup_schema = redact_adapter
        .schema_snapshot()
        .await
        .expect("redact backup schema");
    redact_dest_adapter
        .restore_full(
            redact_backup_schema,
            &mut redact_exports,
            RestoreContext::empty_database(),
        )
        .await
        .expect("restore redacted backup");
    let before_rebuild = redact_dest
        .verify_sort_keys::<BackupOverrideDevice>()
        .await
        .expect("verify before rebuild");
    assert_eq!(before_rebuild.scanned, 1);
    assert_eq!(before_rebuild.mismatched, 1);
    let rebuilt = redact_dest
        .rebuild_sort_keys::<BackupOverrideDevice>(SortKeyRebuildOptions::default())
        .await
        .expect("rebuild sort keys");
    assert_eq!(rebuilt.updated, 1);
    let after_rebuild = redact_dest
        .verify_sort_keys::<BackupOverrideDevice>()
        .await
        .expect("verify after rebuild");
    assert_eq!(after_rebuild.mismatched, 0);

    // 3. Explicit companion shadow Exclude in either order is allowed; weakening it fails closed.
    let explicit_both =
        OrmBackupAdapter::new(source.clone(), vec![BackupOverrideDevice::metadata()])
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address",
                ColumnBackupPolicy::Redact,
            )
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address__sort",
                ColumnBackupPolicy::Exclude,
            );
    explicit_both
        .current_schema_snapshot()
        .await
        .expect("explicit shadow Exclude alongside source Redact succeeds");

    let weaken_shadow =
        OrmBackupAdapter::new(source.clone(), vec![BackupOverrideDevice::metadata()])
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address",
                ColumnBackupPolicy::Redact,
            )
            .with_column_backup_policy(
                "backup_override_devices",
                "ip_address__sort",
                ColumnBackupPolicy::Redact,
            );
    assert!(matches!(
        weaken_shadow.current_schema_snapshot().await,
        Err(BackupError::InvalidColumnBackupPolicyOverride { .. })
    ));
}
