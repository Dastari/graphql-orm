use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use graphql_orm::graphql::orm::{
    DatabaseBackend, Entity, EntityMetadata, Migration, MigrationRunner, OrmSchemaModule,
    SchemaModuleCatalog, SchemaModuleDescriptor, SchemaModel, build_migration_plan,
};
use graphql_orm::prelude::*;
use graphql_orm::sqlx::Row as _;
use graphql_orm_backup::{
    BackupError, BackupObjectIndex, BackupObjectRef, BackupTableExport, ColumnBackupPolicy,
    FullBackupRequest, GraphqlOrmBackupAdapter, LocalBackupRepository, OrmBackupAdapter,
    RestoreContext, RestoreObjectSink, bytes_sha256_hex, create_full_backup, restore_objects,
    restore_snapshot, verify_manifest_and_objects,
};
use tempfile::TempDir;
use uuid::Uuid;

#[cfg(all(feature = "orm-sqlite", feature = "orm-postgres"))]
compile_error!("ORM conformance tests require exactly one database backend");

mod identity_module {
    use super::*;

    #[derive(GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
    #[graphql_entity(
        table = "conformance_identity_accounts",
        plural = "ConformanceIdentityAccounts",
        default_sort = "name ASC"
    )]
    pub(super) struct ConformanceAccount {
        #[primary_key]
        #[filterable(type = "uuid")]
        pub id: graphql_orm::uuid::Uuid,

        pub name: String,

        #[json_field]
        pub profile: Option<serde_json::Value>,

        #[backup(redact)]
        pub secret: String,

        #[backup(exclude)]
        pub ephemeral_token: Option<String>,
    }

    static DESCRIPTOR: SchemaModuleDescriptor = SchemaModuleDescriptor::new(
        "com.example.backup.identity",
        "1.0.0",
        "conformance_identity_",
    );

    pub(super) struct IdentityModule;

    impl OrmSchemaModule for IdentityModule {
        fn descriptor(&self) -> &SchemaModuleDescriptor {
            &DESCRIPTOR
        }

        fn entities(&self) -> &[&'static EntityMetadata] {
            static ENTITIES: OnceLock<Vec<&'static EntityMetadata>> = OnceLock::new();
            ENTITIES.get_or_init(|| vec![ConformanceAccount::metadata()])
        }
    }
}

mod activity_module {
    use super::*;

    #[derive(GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
    #[graphql_entity(
        table = "conformance_activity_events",
        plural = "ConformanceActivityEvents",
        default_sort = "id ASC"
    )]
    pub(super) struct ConformanceEvent {
        #[primary_key]
        #[filterable(type = "uuid")]
        pub id: graphql_orm::uuid::Uuid,

        #[filterable(type = "uuid")]
        pub account_id: Option<graphql_orm::uuid::Uuid>,

        #[json_field]
        pub payload: Option<serde_json::Value>,

        pub note: Option<String>,

        #[graphql(skip)]
        #[relation(
            target = "ConformanceAccount",
            from = "account_id",
            to = "id",
            on_delete = "restrict"
        )]
        pub account: Option<String>,
    }

    static DESCRIPTOR: SchemaModuleDescriptor = SchemaModuleDescriptor::new(
        "com.example.backup.activity",
        "1.0.0",
        "conformance_activity_",
    );

    pub(super) struct ActivityModule;

    impl OrmSchemaModule for ActivityModule {
        fn descriptor(&self) -> &SchemaModuleDescriptor {
            &DESCRIPTOR
        }

        fn entities(&self) -> &[&'static EntityMetadata] {
            static ENTITIES: OnceLock<Vec<&'static EntityMetadata>> = OnceLock::new();
            ENTITIES.get_or_init(|| vec![ConformanceEvent::metadata()])
        }
    }
}

#[cfg(feature = "orm-sqlite")]
type TestPool = graphql_orm::sqlx::SqlitePool;
#[cfg(feature = "orm-postgres")]
type TestPool = graphql_orm::sqlx::PgPool;

#[cfg(feature = "orm-sqlite")]
async fn setup_pool() -> Result<TestPool, Box<dyn std::error::Error>> {
    let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    graphql_orm::sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await?;
    Ok(pool)
}

#[cfg(feature = "orm-postgres")]
async fn setup_pool() -> Result<TestPool, Box<dyn std::error::Error>> {
    let pool = owned_postgres::OwnedPostgres::pool("backup-conformance", 5).await?;
    Ok(pool)
}

fn catalog() -> Result<SchemaModuleCatalog, Box<dyn std::error::Error>> {
    let identity = identity_module::IdentityModule;
    let activity = activity_module::ActivityModule;
    Ok(SchemaModuleCatalog::compose(&[&identity, &activity])?)
}

fn backend() -> DatabaseBackend {
    #[cfg(feature = "orm-sqlite")]
    {
        DatabaseBackend::Sqlite
    }
    #[cfg(feature = "orm-postgres")]
    {
        DatabaseBackend::Postgres
    }
}

async fn apply_schema(
    database: &graphql_orm::db::Database,
    catalog: &SchemaModuleCatalog,
) -> Result<(), Box<dyn std::error::Error>> {
    let plan = build_migration_plan(
        backend(),
        &SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        },
        &catalog.schema_model(),
    );
    let statements: &'static [&'static str] = Box::leak(
        plan.statements
            .iter()
            .map(|statement| Box::leak(statement.clone().into_boxed_str()) as &'static str)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    database
        .apply_migrations(&[Migration {
            version: "orm-0.15-conformance",
            description: "private module backup conformance",
            statements,
        }])
        .await?;
    Ok(())
}

fn account_id() -> Uuid {
    Uuid::parse_str("aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa").expect("valid account uuid")
}

fn event_id() -> Uuid {
    Uuid::parse_str("bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb").expect("valid event uuid")
}

fn object_id() -> Uuid {
    Uuid::parse_str("cccccccc-cccc-4ccc-cccc-cccccccccccc").expect("valid object uuid")
}

fn snapshot_id() -> Uuid {
    Uuid::parse_str("dddddddd-dddd-4ddd-dddd-dddddddddddd").expect("valid snapshot uuid")
}

#[cfg(feature = "orm-sqlite")]
async fn insert_fixture(pool: &TestPool) -> Result<(), Box<dyn std::error::Error>> {
    graphql_orm::sqlx::query(
        "INSERT INTO conformance_identity_accounts
         (id, name, profile, secret, ephemeral_token)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(account_id().to_string())
    .bind("Ada")
    .bind(serde_json::json!({"tier": "research"}).to_string())
    .bind("source-secret")
    .bind("one-time-token")
    .execute(pool)
    .await?;
    graphql_orm::sqlx::query(
        "INSERT INTO conformance_activity_events
         (id, account_id, payload, note)
         VALUES (?, ?, ?, ?)",
    )
    .bind(event_id().to_string())
    .bind(account_id().to_string())
    .bind(serde_json::json!({"kind": "created"}).to_string())
    .bind("source-note")
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(feature = "orm-postgres")]
async fn insert_fixture(pool: &TestPool) -> Result<(), Box<dyn std::error::Error>> {
    graphql_orm::sqlx::query(
        "INSERT INTO conformance_identity_accounts
         (id, name, profile, secret, ephemeral_token)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(account_id())
    .bind("Ada")
    .bind(serde_json::json!({"tier": "research"}))
    .bind("source-secret")
    .bind("one-time-token")
    .execute(pool)
    .await?;
    graphql_orm::sqlx::query(
        "INSERT INTO conformance_activity_events
         (id, account_id, payload, note)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(event_id())
    .bind(account_id())
    .bind(serde_json::json!({"kind": "created"}))
    .bind("source-note")
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(feature = "orm-sqlite")]
async fn assert_restored_rows(pool: &TestPool) -> Result<(), Box<dyn std::error::Error>> {
    let account = graphql_orm::sqlx::query(
        "SELECT id, profile, secret, ephemeral_token
         FROM conformance_identity_accounts",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(account.try_get::<String, _>("id")?, account_id().to_string());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&account.try_get::<String, _>("profile")?)?,
        serde_json::json!({"tier": "research"})
    );
    assert_eq!(
        account.try_get::<String, _>("secret")?,
        "[graphql-orm:redacted]"
    );
    assert_eq!(
        account.try_get::<Option<String>, _>("ephemeral_token")?,
        None
    );

    let event = graphql_orm::sqlx::query(
        "SELECT id, account_id, payload, note
         FROM conformance_activity_events",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(event.try_get::<String, _>("id")?, event_id().to_string());
    assert_eq!(
        event.try_get::<Option<String>, _>("account_id")?,
        Some(account_id().to_string())
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&event.try_get::<String, _>("payload")?)?,
        serde_json::json!({"kind": "created"})
    );
    assert_eq!(
        event.try_get::<Option<String>, _>("note")?,
        Some("[graphql-orm:redacted]".to_string())
    );
    Ok(())
}

#[cfg(feature = "orm-postgres")]
async fn assert_restored_rows(pool: &TestPool) -> Result<(), Box<dyn std::error::Error>> {
    let account = graphql_orm::sqlx::query(
        "SELECT id, profile, secret, ephemeral_token
         FROM conformance_identity_accounts",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(account.try_get::<Uuid, _>("id")?, account_id());
    assert_eq!(
        account.try_get::<serde_json::Value, _>("profile")?,
        serde_json::json!({"tier": "research"})
    );
    assert_eq!(
        account.try_get::<String, _>("secret")?,
        "[graphql-orm:redacted]"
    );
    assert_eq!(
        account.try_get::<Option<String>, _>("ephemeral_token")?,
        None
    );

    let event = graphql_orm::sqlx::query(
        "SELECT id, account_id, payload, note
         FROM conformance_activity_events",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(event.try_get::<Uuid, _>("id")?, event_id());
    assert_eq!(
        event.try_get::<Option<Uuid>, _>("account_id")?,
        Some(account_id())
    );
    assert_eq!(
        event.try_get::<serde_json::Value, _>("payload")?,
        serde_json::json!({"kind": "created"})
    );
    assert_eq!(
        event.try_get::<Option<String>, _>("note")?,
        Some("[graphql-orm:redacted]".to_string())
    );
    Ok(())
}

struct FixedObjectIndex {
    object: BackupObjectRef,
    bytes: Bytes,
}

#[async_trait]
impl BackupObjectIndex for FixedObjectIndex {
    async fn objects_from_incremental_export(
        &self, parent_snapshot_id: Uuid, _changes: &[graphql_orm_backup::BackupChangeExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        self.list_objects_for_incremental_backup(parent_snapshot_id).await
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
        Err(BackupError::UnsupportedOperation {
            operation: "conformance fixture has no change journal".to_string(),
        })
    }

    async fn load_object(&self, _object: &BackupObjectRef) -> Result<Bytes, BackupError> {
        Ok(self.bytes.clone())
    }
}

#[derive(Default)]
struct RecordingObjectSink {
    restored: Arc<Mutex<Vec<(BackupObjectRef, Bytes)>>>,
}

#[async_trait]
impl RestoreObjectSink for RecordingObjectSink {
    async fn restore_object(
        &self,
        object: BackupObjectRef,
        bytes: Bytes,
    ) -> Result<(), BackupError> {
        self.restored
            .lock()
            .expect("restored object lock")
            .push((object, bytes));
        Ok(())
    }
}

#[tokio::test]
#[cfg_attr(
    feature = "orm-postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn private_modules_round_trip_through_graphql_orm_016(
) -> Result<(), Box<dyn std::error::Error>> {
    let pool = setup_pool().await?;
    let database = Arc::new(graphql_orm::db::Database::new(pool.clone()));
    let catalog = catalog()?;
    assert_eq!(catalog.modules().len(), 2);
    assert_eq!(catalog.entities().len(), 2);
    apply_schema(database.as_ref(), &catalog).await?;
    insert_fixture(&pool).await?;

    let base_adapter = OrmBackupAdapter::new(database.clone(), catalog.entities().to_vec());
    let base_snapshot = base_adapter.current_schema_snapshot().await?;
    let adapter = OrmBackupAdapter::new(database.clone(), catalog.entities().to_vec())
        .with_column_backup_policy(
            "conformance_activity_events",
            "note",
            ColumnBackupPolicy::Redact,
        );
    let overridden_snapshot = adapter.current_schema_snapshot().await?;
    assert_ne!(base_snapshot.schema_hash, overridden_snapshot.schema_hash);

    let weakening_adapter =
        OrmBackupAdapter::new(database.clone(), catalog.entities().to_vec())
            .with_column_backup_policy(
                "conformance_identity_accounts",
                "secret",
                ColumnBackupPolicy::Include,
            );
    assert!(matches!(
        weakening_adapter.current_schema_snapshot().await,
        Err(BackupError::InvalidColumnBackupPolicyOverride { .. })
    ));

    let mut incompatible_schema = adapter.schema_snapshot().await?;
    incompatible_schema.schema_hash.push_str("-different");
    assert!(matches!(
        adapter
            .restore_full(
                incompatible_schema,
                &mut Vec::<BackupTableExport>::new(),
                RestoreContext::empty_database(),
            )
            .await,
        Err(BackupError::RestoreSchemaMismatch { .. })
    ));

    let object_bytes = Bytes::from_static(b"exact-conformance-object");
    let object = BackupObjectRef {
        object_id: object_id(),
        storage_key: "conformance/original.bin".to_string(),
        sha256_hex: bytes_sha256_hex(&object_bytes),
        size_bytes: object_bytes.len() as u64,
        mime_type: Some("application/octet-stream".to_string()),
    };
    let objects = FixedObjectIndex {
        object: object.clone(),
        bytes: object_bytes.clone(),
    };
    let temp = TempDir::new()?;
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let backup = create_full_backup(
        &repository,
        &adapter,
        &objects,
        FullBackupRequest {
            snapshot_id: snapshot_id(),
            created_at: 1_775_174_400,
            app_id: "orm-private-module-conformance".to_string(),
            app_version: "0.6.0".to_string(),
        },
    )
    .await?;
    verify_manifest_and_objects(&repository, &backup.manifest).await?;

    adapter.clear_restore_target().await?;
    assert!(adapter.restore_target_is_empty().await?);
    let result = restore_snapshot(
        &repository,
        &adapter,
        snapshot_id(),
        RestoreContext::empty_database(),
    )
    .await?;
    assert_eq!(result.full_table_count, 2);
    assert_eq!(result.full_row_count, 2);
    assert_restored_rows(&pool).await?;

    let sink = RecordingObjectSink::default();
    restore_objects(&repository, &backup.manifest, &sink).await?;
    assert_eq!(
        sink.restored
            .lock()
            .expect("restored object lock")
            .as_slice(),
        &[(object, object_bytes)]
    );

    let invalid_context = RestoreContext {
        mode: graphql_orm_backup::RestoreMode::EmptyDatabase,
        disable_policies: false,
        disable_change_journal: true,
    };
    let current_schema = adapter.schema_snapshot().await?;
    assert!(matches!(
        adapter
            .restore_full(
                current_schema,
                &mut Vec::<BackupTableExport>::new(),
                invalid_context,
            )
            .await,
        Err(BackupError::InvalidRestoreContext { .. })
    ));

    Ok(())
}

/// `restore_full` restores every table in one transaction: a later table the
/// database refuses rolls back the tables restored before it, so the target is
/// empty again and the same restore can be retried without cleanup.
#[tokio::test]
#[cfg_attr(
    feature = "orm-postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn a_failed_table_leaves_the_restore_target_empty() -> Result<(), Box<dyn std::error::Error>>
{
    let pool = setup_pool().await?;
    let database = Arc::new(graphql_orm::db::Database::new(pool.clone()));
    let catalog = catalog()?;
    apply_schema(database.as_ref(), &catalog).await?;
    insert_fixture(&pool).await?;
    let adapter = OrmBackupAdapter::new(database.clone(), catalog.entities().to_vec())
        .with_column_backup_policy(
            "conformance_activity_events",
            "note",
            ColumnBackupPolicy::Redact,
        );
    let schema = adapter.schema_snapshot().await?;
    let mut export = Vec::new();
    adapter.export_full(&mut export).await?;
    adapter.clear_restore_target().await?;

    // Events restore after the accounts they reference.
    #[cfg(feature = "orm-sqlite")]
    let (refuse, allow): (&[&str], &str) = (
        &["CREATE TRIGGER conformance_refuse BEFORE INSERT ON conformance_activity_events BEGIN SELECT RAISE(ABORT, 'events are refused'); END"],
        "DROP TRIGGER conformance_refuse",
    );
    #[cfg(feature = "orm-postgres")]
    let (refuse, allow): (&[&str], &str) = (
        &[
            "CREATE OR REPLACE FUNCTION conformance_refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'events are refused'; END $$",
            "CREATE TRIGGER conformance_refuse BEFORE INSERT ON conformance_activity_events FOR EACH ROW EXECUTE FUNCTION conformance_refuse()",
        ],
        "DROP TRIGGER conformance_refuse ON conformance_activity_events",
    );
    for statement in refuse {
        graphql_orm::sqlx::query(statement).execute(&pool).await?;
    }
    let mut first_attempt = export.clone();
    let error = adapter
        .restore_full(
            schema.clone(),
            &mut first_attempt,
            RestoreContext::empty_database(),
        )
        .await
        .expect_err("the events table is refused");
    assert!(error.to_string().contains("events are refused"), "{error}");
    assert!(
        adapter.restore_target_is_empty().await?,
        "the accounts restored before the failure are rolled back"
    );

    graphql_orm::sqlx::query(allow).execute(&pool).await?;
    adapter
        .restore_full(schema, &mut export, RestoreContext::empty_database())
        .await?;
    assert_restored_rows(&pool).await?;
    Ok(())
}

fn test_manifest_authenticator() -> graphql_orm_backup::ManifestAuthenticator {
    graphql_orm_backup::ManifestAuthenticator::new(
        graphql_orm_backup::ManifestKey::from_bytes(&[7; 32]).expect("test manifest key"),
    ).with_repository_identity(uuid::Uuid::from_u128(1))
}

#[cfg(feature = "orm-postgres")]
#[tokio::test]
#[ignore = "requires test-owned PostgreSQL and graphql-orm/change-journal; run the backup-postgres owned lane"]
async fn journaled_target_clear_uses_the_restore_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let pool = setup_pool().await?;
    let database = Arc::new(graphql_orm::db::Database::new(pool.clone()));
    let catalog = catalog()?;
    apply_schema(database.as_ref(), &catalog).await?;
    insert_fixture(&pool).await?;
    database.ensure_change_journal_recorder(catalog.entities()).await?;
    graphql_orm::sqlx::query("TRUNCATE conformance_activity_events")
        .execute(&pool)
        .await
        .expect_err("ordinary truncation must be refused by the installed recorder");
    let adapter = OrmBackupAdapter::new(database, catalog.entities().to_vec());
    adapter.clear_restore_target().await?;
    assert!(adapter.restore_target_is_empty().await?);
    Ok(())
}

#[cfg(feature = "orm-sqlite")]
#[tokio::test]
async fn read_snapshot_refuses_backup_target_clear() -> Result<(), Box<dyn std::error::Error>> {
    use graphql_orm::sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    let directory = TempDir::new()?;
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(directory.path().join("backup.sqlite"))
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await?;
    let database = Arc::new(Database::new(pool.clone()));
    let catalog = catalog()?;
    apply_schema(database.as_ref(), &catalog).await?;
    insert_fixture(&pool).await?;

    let adapter = OrmBackupAdapter::new(database.clone(), catalog.entities().to_vec());
    let result = database
        .read_snapshot_transaction(|_| Box::pin(async move {
            assert!(matches!(
                adapter.clear_restore_target().await,
                Err(BackupError::Database { .. }),
            ));
            Ok(())
        }))
        .await;
    assert!(matches!(result, Err(ReadSnapshotError::WriteRefused)));
    let counts: (i64, i64) = graphql_orm::sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM conformance_identity_accounts), \
                (SELECT COUNT(*) FROM conformance_activity_events)",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(counts, (1, 1));
    pool.close().await;
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "orm-postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn externally_managed_database_refuses_adapter_and_repository_operations()
-> Result<(), Box<dyn std::error::Error>> {
    use graphql_orm_backup::{
        IncrementalBackupRequest, OrmBackupObjectIndex, OrmObjectIndexColumns,
        create_incremental_backup, plan_full_backup,
    };
    use graphql_orm_storage::LocalStorageBackend;

    #[cfg(feature = "orm-postgres")]
    let pool = owned_postgres::OwnedPostgres::pool("external-backup-adapter", 1).await?;
    #[cfg(feature = "orm-postgres")]
    graphql_orm::sqlx::query("SET statement_timeout = '5s'")
        .execute(&pool)
        .await?;
    #[cfg(feature = "orm-sqlite")]
    let pool = setup_pool().await?;

    let catalog = catalog()?;
    let owned = Database::new(pool.clone());
    apply_schema(&owned, &catalog).await?;
    let db = Arc::new(
        Database::builder(pool.clone())
            .externally_managed_backup_restore(true)
            .build(),
    );
    graphql_orm::sqlx::query("INSERT INTO conformance_identity_accounts (id, name, secret) VALUES ('a8bcc8ec-a7ee-4a13-8516-2ac3952e9aed', 'original', 'original')")
        .execute(&pool)
        .await?;

    let owned_adapter = OrmBackupAdapter::new(Arc::new(owned), catalog.entities().to_vec());
    let schema = owned_adapter.schema_snapshot().await?;
    let mut rows = Vec::new();
    owned_adapter.export_full(&mut rows).await?;
    let adapter = OrmBackupAdapter::new(db.clone(), catalog.entities().to_vec());
    let temp = TempDir::new()?;
    let object_store = TempDir::new()?;
    let external_index = OrmBackupObjectIndex::new(
        db,
        catalog.entities().to_vec(),
        OrmObjectIndexColumns {
            table_name: "conformance_identity_accounts".into(),
            object_id_column: "id".into(),
            storage_key_column: "name".into(),
            sha256_hex_column: "secret".into(),
            size_bytes_column: "size".into(),
            mime_type_column: None,
        },
        Arc::new(LocalStorageBackend::new(object_store.path())),
    );
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator());
    let objects = FixedObjectIndex {
        object: BackupObjectRef {
            object_id: Uuid::new_v4(),
            storage_key: "object".into(),
            sha256_hex: bytes_sha256_hex(&[]),
            size_bytes: 0,
            mime_type: None,
        },
        bytes: Bytes::new(),
    };
    let full = FullBackupRequest {
        snapshot_id: Uuid::new_v4(),
        created_at: 0,
        app_id: "external-backup".into(),
        app_version: "1".into(),
    };
    let incremental = IncrementalBackupRequest {
        snapshot_id: Uuid::new_v4(),
        parent_snapshot_id: full.snapshot_id,
        created_at: 0,
        app_id: full.app_id.clone(),
        app_version: full.app_version.clone(),
    };

    for error in [
        external_index
            .list_objects_for_full_backup()
            .await
            .unwrap_err(),
        external_index
            .list_objects_for_incremental_backup(full.snapshot_id)
            .await
            .unwrap_err(),
        external_index
            .start_full_export_object_collection()
            .await
            .err()
            .expect("full export collection refusal"),
        external_index
            .objects_from_incremental_export(full.snapshot_id, &[])
            .await
            .unwrap_err(),
        external_index
            .load_object(&objects.object)
            .await
            .unwrap_err(),
        external_index
            .load_object_stream(&objects.object)
            .await
            .expect_err("stream refusal"),
        plan_full_backup(&owned_adapter, &external_index)
            .await
            .unwrap_err(),
        create_full_backup(&repository, &owned_adapter, &external_index, full.clone())
            .await
            .unwrap_err(),
        adapter.current_schema_snapshot().await.unwrap_err(),
        adapter.schema_snapshot().await.unwrap_err(),
        adapter.export_full(&mut Vec::new()).await.unwrap_err(),
        adapter
            .export_incremental(full.snapshot_id)
            .await
            .unwrap_err(),
        adapter.restore_target_is_empty().await.unwrap_err(),
        adapter.clear_restore_target().await.unwrap_err(),
        adapter
            .restore_full(schema, &mut rows, RestoreContext::empty_database())
            .await
            .unwrap_err(),
        adapter
            .restore_incremental(vec![], RestoreContext::empty_database())
            .await
            .unwrap_err(),
        plan_full_backup(&adapter, &objects).await.unwrap_err(),
        create_full_backup(&repository, &adapter, &objects, full.clone())
            .await
            .unwrap_err(),
        create_incremental_backup(&repository, &adapter, &objects, incremental)
            .await
            .unwrap_err(),
        restore_snapshot(
            &repository,
            &adapter,
            full.snapshot_id,
            RestoreContext::empty_database(),
        )
        .await
        .unwrap_err(),
        restore_snapshot(
            &repository,
            &adapter,
            full.snapshot_id,
            RestoreContext::dry_run(),
        )
        .await
        .unwrap_err(),
    ] {
        assert!(
            matches!(error, BackupError::BackupRestoreExternallyManaged(_)),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .contains("BACKUP_RESTORE_EXTERNALLY_MANAGED")
        );
        assert_eq!(std::fs::read_dir(temp.path())?.count(), 0);
    }
    let name: String =
        graphql_orm::sqlx::query_scalar("SELECT name FROM conformance_identity_accounts")
            .fetch_one(&pool)
            .await?;
    assert_eq!(name, "original");
    Ok(())
}

#[cfg(feature = "orm-sqlite")]
#[tokio::test]
async fn restore_full_enforces_emptiness_inside_write_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let pool = setup_pool().await?;
    let database = Arc::new(Database::new(pool.clone()));
    let catalog = catalog()?;
    apply_schema(database.as_ref(), &catalog).await?;
    insert_fixture(&pool).await?;

    let adapter = OrmBackupAdapter::new(database, catalog.entities().to_vec());
    let schema = adapter.schema_snapshot().await?;
    let mut export = Vec::new();
    adapter.export_full(&mut export).await?;
    adapter.clear_restore_target().await?;
    assert!(adapter.restore_target_is_empty().await?);

    // Simulate a concurrent writer inserting a row after preflight emptiness
    // succeeded (TOCTOU window before `restore_full` begins its transaction).
    graphql_orm::sqlx::query(
        "INSERT INTO conformance_identity_accounts (id, name, profile, secret, ephemeral_token) VALUES (?1, ?2, ?3, ?4, ?5)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind("concurrent-row")
    .bind(serde_json::json!({"tier": "concurrent"}).to_string())
    .bind("secret")
    .bind("token")
    .execute(&pool)
    .await?;
    assert!(!adapter.restore_target_is_empty().await?);

    let err = adapter
        .restore_full(schema, &mut export, RestoreContext::empty_database())
        .await
        .expect_err("restore_full must reject non-empty target inside its write transaction");
    assert!(
        err.to_string().contains("already contains"),
        "expected transactional emptiness rejection, got {err}"
    );
    let names: Vec<String> =
        graphql_orm::sqlx::query_scalar("SELECT name FROM conformance_identity_accounts")
            .fetch_all(&pool)
            .await?;
    assert_eq!(names, vec!["concurrent-row".to_string()]);
    Ok(())
}

#[cfg(feature = "orm-sqlite")]
#[tokio::test]
async fn streaming_restore_snapshot_rolls_back_first_table_atomically_when_second_table_fails_stage_limit()
-> Result<(), Box<dyn std::error::Error>> {
    use graphql_orm_backup::{
        BackupByteLimit, BackupCapacityLimits, BackupRepository, RestoreFailurePhase,
        decompress_payload,
    };

    let pool = setup_pool().await?;
    let database = Arc::new(Database::new(pool.clone()));
    let catalog = catalog()?;
    apply_schema(database.as_ref(), &catalog).await?;
    insert_fixture(&pool).await?;

    let adapter = OrmBackupAdapter::new(database, catalog.entities().to_vec());
    let temp = TempDir::new()?;
    // Keep zstd's frame window at the 1 KiB minimum (`window_log = 10`) so
    // lowering `stage_bytes` on restore isolates aggregate stage accounting.
    let repository = LocalBackupRepository::new(temp.path())
        .with_manifest_authenticator(test_manifest_authenticator())
        .with_capacity_limits(BackupCapacityLimits {
            decompressed_bytes: BackupByteLimit::Bytes(1024),
            ..BackupCapacityLimits::default()
        });
    let objects = FixedObjectIndex {
        object: BackupObjectRef {
            object_id: Uuid::new_v4(),
            storage_key: "object".into(),
            sha256_hex: bytes_sha256_hex(&[]),
            size_bytes: 0,
            mime_type: None,
        },
        bytes: Bytes::new(),
    };
    let snapshot_id = Uuid::new_v4();
    let backup = create_full_backup(
        &repository,
        &adapter,
        &objects,
        FullBackupRequest {
            snapshot_id,
            created_at: 1_775_174_400,
            app_id: "conformance-streaming".into(),
            app_version: "1.0.0".into(),
        },
    )
    .await?;
    assert_eq!(backup.manifest.database.tables.len(), 2);

    // Measure uncompressed lengths of both tables and set `stage_bytes` so the
    // first table fits and imports inside the transaction while the second table
    // crosses the stage ceiling.
    let mut table_lengths = Vec::new();
    for entry in &backup.manifest.database.tables {
        let compressed = repository.get_blob(&entry.content_key).await?;
        let decoded = decompress_payload(&compressed)?;
        table_lengths.push(decoded.len() as u64);
    }
    let first_table_max = *table_lengths.iter().max().expect("two tables");
    let combined: u64 = table_lengths.iter().sum();
    assert!(combined > first_table_max);

    adapter.clear_restore_target().await?;
    assert!(adapter.restore_target_is_empty().await?);

    let limited = repository.with_capacity_limits(BackupCapacityLimits {
        stage_bytes: BackupByteLimit::Bytes(first_table_max),
        ..BackupCapacityLimits::default()
    });
    let err = restore_snapshot(
        &limited,
        &adapter,
        snapshot_id,
        RestoreContext::empty_database(),
    )
    .await
    .expect_err("second table crossing stage_bytes must fail restore");
    match err {
        BackupError::RestoreStageFailed { progress, source } => {
            assert_eq!(progress.phase, RestoreFailurePhase::Apply);
            assert!(
                matches!(*source, BackupError::CapacityExceeded { .. }),
                "typed CapacityExceeded must survive OrmBackupAdapter::restore_full, got {source:?}"
            );
        }
        other => panic!("expected RestoreStageFailed, got {other:?}"),
    }

    // Both tables must be completely empty because table 1 rolled back atomically.
    for table in [
        "conformance_identity_accounts",
        "conformance_activity_events",
    ] {
        let count: i64 = graphql_orm::sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            count, 0,
            "table {table} must roll back atomically when table 2 fails"
        );
    }
    Ok(())
}
