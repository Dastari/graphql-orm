//! Locked point reads use only test-owned databases.
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "mssql"))),
    all(feature = "mssql", not(any(feature = "sqlite", feature = "postgres")))
))]

use graphql_orm::{db::Database, graphql::orm::*};
use std::time::Duration;

#[cfg(feature = "mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

#[cfg(feature = "sqlite")]
type Backend = SqliteBackend;
#[cfg(feature = "postgres")]
type Backend = PostgresBackend;
#[cfg(feature = "mssql")]
type Backend = MssqlBackend;

fn schema() -> ValidatedRuntimeSchema {
    let field_id = |name| FieldId::new(name).unwrap();
    RuntimeSchema {
        format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
        repository_only: true,
        collections: vec![RuntimeCollection {
            id: CollectionId::new("parents").unwrap(),
            api_type_name: "Parent".into(),
            api_plural_name: "Parents".into(),
            physical_table: "order".into(),
            primary_key: vec![field_id("id")],
            fields: [
                ("id", "id", RuntimeValueKind::Integer),
                ("scope", "select", RuntimeValueKind::String),
            ]
            .into_iter()
            .map(|(name, column, value_kind)| RuntimeField {
                description: None,
                classification: None,
                export: None,
                id: field_id(name),
                api_name: name.into(),
                physical_column: column.into(),
                value_kind,
                nullable: false,
                unique: false,
                filterable: true,
                sortable: false,
                generated: false,
                default: None,
                format: None,
                auto_timestamp: None,
                auto_actor: None,
            })
            .collect(),
            node_identity: None,
            live_subscriptions: None,
            classification: None,
            description: None,
            append_only: false,
            retention_purge: false,
            relations: vec![RuntimeRelation {
                id: RelationId::new("peer").unwrap(),
                api_name: "peer".into(),
                target: CollectionId::new("parents").unwrap(),
                key_pairs: vec![RelationKeyPair {
                    source: field_id("id"),
                    target: field_id("id"),
                }],
                cardinality: RelationCardinality::One,
                enforce_foreign_key: false,
                on_delete: None,
                description: None,
                classification: None,
                export: None,
                join: None,
            }],
            indexes: vec![],
            composite_unique: vec![],
            default_order: vec![],
            label_fields: vec![],
            search: None,
        }],
    }
    .validate()
    .unwrap()
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires an owned database"
)]
async fn locked_reads_are_projected_scoped_and_held_until_transaction_end() {
    #[cfg(feature = "sqlite")]
    let path = std::env::temp_dir().join(format!(
        "graphql-orm-locked-read-{}.sqlite",
        graphql_orm::uuid::Uuid::new_v4()
    ));
    #[cfg(feature = "sqlite")]
    let db = Database::<Backend>::new(
        graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(3)
            .connect_with(
                graphql_orm::sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true)
                    .busy_timeout(Duration::ZERO),
            )
            .await
            .unwrap(),
    );
    #[cfg(feature = "postgres")]
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-locked-point-read").unwrap();
    #[cfg(feature = "postgres")]
    let db = Database::<Backend>::connect_postgres(&owned.url)
        .await
        .unwrap();
    #[cfg(feature = "mssql")]
    let mut owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    #[cfg(feature = "mssql")]
    let db = Database::<Backend>::new(
        graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(&owned.connection_string)
            .await
            .unwrap(),
    );

    let dialect = Backend::DIALECT;
    let table = dialect.quote_identifier("order");
    let id = dialect.quote_identifier("id");
    let scope = dialect.quote_identifier("select");
    let text_type = if cfg!(feature = "mssql") {
        "NVARCHAR(80)"
    } else {
        "TEXT"
    };
    let mut setup = MutationContext::begin(&db, TransactionMode::StateMachine)
        .await
        .unwrap();
    setup.execute(
        &format!("CREATE TABLE {table} ({id} BIGINT NOT NULL PRIMARY KEY, {scope} {text_type} NOT NULL)"),
        &[],
    ).await.unwrap();
    setup
        .execute(
            &format!("INSERT INTO {table} VALUES (1, 'north'), (2, 'south')"),
            &[],
        )
        .await
        .unwrap();
    setup.commit_and_emit().await.unwrap();

    let schema = schema();
    let parent = schema
        .resolve_collection(&CollectionId::new("parents").unwrap())
        .unwrap();
    let scope_field = schema
        .resolve_field(&parent, &FieldId::new("scope").unwrap())
        .unwrap();
    let id_field = schema
        .resolve_field(&parent, &FieldId::new("id").unwrap())
        .unwrap();
    let projection = schema
        .resolve_projection(&parent, std::slice::from_ref(&scope_field))
        .unwrap();
    let read = |key, required: &str, filter: Option<RuntimePredicate>| {
        let key = schema
            .runtime_key(&parent, &[(id_field.clone(), RuntimeValue::Integer(key))])
            .unwrap();
        let row = schema
            .runtime_compare(
                &parent,
                &scope_field,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String(required.into()),
                Default::default(),
            )
            .unwrap();
        schema
            .runtime_key_read_request(&key, &projection, &row, filter.as_ref(), Default::default())
            .unwrap()
    };
    let mode = if cfg!(feature = "sqlite") {
        TransactionMode::StateMachine
    } else {
        TransactionMode::Default
    };
    let mut tx = MutationContext::begin(&db, mode).await.unwrap();
    let matching = read(1, "north", None);
    let row = tx
        .execute_runtime_key_read_locked(&matching, RuntimeRowLockMode::ForShare)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.string(&scope_field).unwrap(), "north");
    assert!(matches!(
        row.state(&id_field).unwrap(),
        RuntimeFieldState::Unloaded
    ));
    assert!(
        tx.execute_runtime_key_exists_locked(&matching, RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );

    let rejected_filter = schema
        .runtime_compare(
            &parent,
            &scope_field,
            RuntimeScalarOperator::Eq,
            RuntimeValue::String("south".into()),
            Default::default(),
        )
        .unwrap();
    for request in [
        read(2, "north", None),
        read(99, "north", None),
        read(1, "north", Some(rejected_filter)),
        read(1, "NORTH", None),
        read(1, "north ", None),
    ] {
        assert!(
            !tx.execute_runtime_key_exists_locked(&request, RuntimeRowLockMode::ForShare)
                .await
                .unwrap()
        );
        assert!(
            tx.execute_runtime_key_read_locked(&request, RuntimeRowLockMode::ForShare)
                .await
                .unwrap()
                .is_none()
        );
    }

    for (op, value, expected) in [
        (RuntimeScalarOperator::Contains, "ort", true),
        (RuntimeScalarOperator::Contains, "%", false),
        (RuntimeScalarOperator::Contains, "", true),
        (RuntimeScalarOperator::StartsWith, "Nor", false),
        (RuntimeScalarOperator::EndsWith, "th", true),
        (RuntimeScalarOperator::EndsWith, "north ", false),
        (RuntimeScalarOperator::EndsWith, "", true),
    ] {
        let filter = schema
            .runtime_compare(
                &parent,
                &scope_field,
                op,
                RuntimeValue::String(value.into()),
                Default::default(),
            )
            .unwrap();
        assert_eq!(
            tx.execute_runtime_key_exists_locked(
                &read(1, "north", Some(filter)),
                RuntimeRowLockMode::ForShare
            )
            .await
            .unwrap(),
            expected,
        );
    }

    let peer = schema
        .resolve_relation(&parent, &RelationId::new("peer").unwrap())
        .unwrap();
    let relation_filter = |filter, grant| {
        schema
            .runtime_relation_filter(
                &parent,
                &peer,
                RuntimeRelationQuantifier::Is,
                filter,
                grant,
                Default::default(),
            )
            .unwrap()
    };
    let scope_filter = |value: &str| {
        schema
            .runtime_compare(
                &parent,
                &scope_field,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String(value.into()),
                Default::default(),
            )
            .unwrap()
    };
    for (grant, expected) in [("north", true), ("south", false)] {
        let nested = relation_filter(Some(scope_filter("north")), Some(scope_filter(grant)));
        let filter = relation_filter(Some(nested), None);
        assert_eq!(
            tx.execute_runtime_key_exists_locked(
                &read(1, "north", Some(filter)),
                RuntimeRowLockMode::ForShare
            )
            .await
            .unwrap(),
            expected,
        );
    }
    let key = schema
        .runtime_key(&parent, &[(id_field.clone(), RuntimeValue::Integer(1))])
        .unwrap();
    let limits = RuntimeQueryLimits {
        max_bind_parameters: 1,
        ..Default::default()
    };
    assert_eq!(
        schema
            .runtime_key_read_request(&key, &projection, &scope_filter("north"), None, limits)
            .unwrap_err()
            .code(),
        RuntimeKeyReadErrorCode::LimitExceeded,
    );

    let update = format!("UPDATE {table} SET {scope} = 'moved' WHERE {id} = 1");
    let competing_update = || async {
        let mut competitor = MutationContext::begin(&db, TransactionMode::Default)
            .await
            .unwrap();
        #[cfg(feature = "postgres")]
        competitor
            .execute("SET LOCAL lock_timeout = '100ms'", &[])
            .await
            .unwrap();
        #[cfg(feature = "mssql")]
        competitor
            .execute("SET LOCK_TIMEOUT 100", &[])
            .await
            .unwrap();
        let result = competitor.execute(&update, &[]).await;
        competitor.rollback().await.unwrap();
        result
    };
    let denied = tokio::time::timeout(Duration::from_secs(10), competing_update())
        .await
        .unwrap()
        .unwrap_err();
    let code = denied.as_database_error().and_then(|error| error.code());
    #[cfg(feature = "postgres")]
    assert_eq!(code.as_deref(), Some("55P03"));
    #[cfg(feature = "mssql")]
    assert_eq!(code.as_deref(), Some("1222"));
    #[cfg(feature = "sqlite")]
    assert_eq!(code.as_deref(), Some("5"));

    tx.execute(&format!("INSERT INTO {table} VALUES (3, 'north')"), &[])
        .await
        .unwrap();
    assert!(
        tx.execute_runtime_key_exists_locked(
            &read(3, "north", None),
            RuntimeRowLockMode::ForUpdate
        )
        .await
        .unwrap()
    );
    tx.rollback().await.unwrap();

    competing_update().await.unwrap();
    #[cfg(feature = "sqlite")]
    {
        let mut deferred = MutationContext::begin(&db, TransactionMode::Default)
            .await
            .unwrap();
        assert_eq!(
            deferred
                .execute_runtime_key_exists_locked(&matching, RuntimeRowLockMode::ForShare)
                .await
                .unwrap_err()
                .code(),
            RuntimeKeyReadErrorCode::InvalidTransactionMode,
        );
        assert!(
            deferred
                .execute_runtime_key_exists_locked(&matching, RuntimeRowLockMode::None)
                .await
                .unwrap()
        );
        deferred.rollback().await.unwrap();
    }
    #[cfg(feature = "postgres")]
    {
        let mut tx = MutationContext::begin(&db, TransactionMode::StateMachine)
            .await
            .unwrap();
        assert!(
            tx.execute_runtime_key_exists_locked(&matching, RuntimeRowLockMode::ForKeyShare)
                .await
                .unwrap()
        );
        // This lock protects identity and permits an update to a non-key column.
        competing_update().await.unwrap();
        tx.rollback().await.unwrap();
    }
    let mut duplicates = schema.schema().clone();
    duplicates.collections[0].physical_table = "duplicate_parents".into();
    let duplicate_schema = duplicates.validate().unwrap();
    let duplicate_parent = duplicate_schema.resolve_collection(parent.id()).unwrap();
    let duplicate_id = duplicate_schema
        .resolve_field(&duplicate_parent, id_field.id())
        .unwrap();
    let duplicate_scope = duplicate_schema
        .resolve_field(&duplicate_parent, scope_field.id())
        .unwrap();
    let duplicate_key = duplicate_schema
        .runtime_key(
            &duplicate_parent,
            &[(duplicate_id, RuntimeValue::Integer(1))],
        )
        .unwrap();
    let projection = duplicate_schema
        .resolve_projection(&duplicate_parent, &[duplicate_scope])
        .unwrap();
    let required = duplicate_schema
        .runtime_and(&duplicate_parent, vec![], Default::default())
        .unwrap();
    let duplicate_request = duplicate_schema
        .runtime_key_read_request(
            &duplicate_key,
            &projection,
            &required,
            None,
            Default::default(),
        )
        .unwrap();
    let duplicates = dialect.quote_identifier("duplicate_parents");
    let mut tx = MutationContext::begin(&db, mode).await.unwrap();
    tx.execute(
        &format!("CREATE TABLE {duplicates} ({id} BIGINT NOT NULL, {scope} {text_type} NOT NULL)"),
        &[],
    )
    .await
    .unwrap();
    tx.execute(
        &format!("INSERT INTO {duplicates} VALUES (1, 'north'), (1, 'north')"),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        tx.execute_runtime_key_read_locked(&duplicate_request, RuntimeRowLockMode::ForUpdate)
            .await
            .unwrap_err()
            .code(),
        RuntimeKeyReadErrorCode::UnexpectedMultiplicity,
    );
    assert_eq!(
        tx.execute_runtime_key_exists_locked(&duplicate_request, RuntimeRowLockMode::ForUpdate)
            .await
            .unwrap_err()
            .code(),
        RuntimeKeyReadErrorCode::UnexpectedMultiplicity,
    );
    tx.rollback().await.unwrap();

    #[cfg(feature = "sqlite")]
    {
        db.pool().close().await;
        std::fs::remove_file(path).unwrap();
    }
    #[cfg(any(feature = "postgres", feature = "mssql"))]
    {
        drop(db);
        owned.cleanup().unwrap();
    }
}
