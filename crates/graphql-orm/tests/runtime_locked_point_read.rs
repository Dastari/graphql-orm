//! Locked point reads use only test-owned databases.
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres")))
))]

#[cfg(any(feature = "sqlite", feature = "postgres"))]
use futures::future::BoxFuture;
use graphql_orm::{db::Database, graphql::orm::*, uuid::Uuid};
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "_mssql")]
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
#[cfg(feature = "_mssql")]
type Backend = MssqlBackend;

fn field(
    id: &str,
    name: &str,
    column: &str,
    value_kind: RuntimeValueKind,
    nullable: bool,
    filterable: bool,
) -> RuntimeField {
    RuntimeField {
        description: None,
        classification: None,
        export: None,
        id: FieldId::new(id).unwrap(),
        api_name: name.into(),
        physical_column: column.into(),
        value_kind,
        nullable,
        unique: false,
        filterable,
        sortable: false,
        generated: false,
        default: None,
        format: None,
        auto_timestamp: None,
        auto_actor: None,
    }
}

fn schema() -> ValidatedRuntimeSchema {
    let field_id = |name| FieldId::new(name).unwrap();
    RuntimeSchema {
        format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
        repository_only: true,
        collections: vec![
            RuntimeCollection {
                id: CollectionId::new("parents").unwrap(),
                api_type_name: "Parent".into(),
                api_plural_name: "Parents".into(),
                physical_table: "order".into(),
                primary_key: vec![field_id("id")],
                fields: vec![
                    field("id", "id", "id", RuntimeValueKind::Integer, false, true),
                    field(
                        "scope",
                        "scope",
                        "select",
                        RuntimeValueKind::String,
                        false,
                        true,
                    ),
                ],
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
            },
            RuntimeCollection {
                id: CollectionId::new("children").unwrap(),
                api_type_name: "Child".into(),
                api_plural_name: "Children".into(),
                physical_table: "child_items".into(),
                primary_key: vec![field_id("child_id")],
                fields: vec![
                    field(
                        "child_id",
                        "id",
                        "id",
                        RuntimeValueKind::Integer,
                        false,
                        false,
                    ),
                    field(
                        "child_parent_id",
                        "parent_id",
                        "parent_id",
                        RuntimeValueKind::Integer,
                        false,
                        false,
                    ),
                    field(
                        "child_title",
                        "title",
                        "title",
                        RuntimeValueKind::String,
                        false,
                        true,
                    ),
                ],
                node_identity: None,
                live_subscriptions: None,
                classification: None,
                description: None,
                append_only: false,
                retention_purge: false,
                relations: vec![RuntimeRelation {
                    id: RelationId::new("parent").unwrap(),
                    api_name: "parent".into(),
                    target: CollectionId::new("parents").unwrap(),
                    key_pairs: vec![RelationKeyPair {
                        source: field_id("child_parent_id"),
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
            },
            RuntimeCollection {
                id: CollectionId::new("string_keys").unwrap(),
                api_type_name: "StringKey".into(),
                api_plural_name: "StringKeys".into(),
                physical_table: "string_key_rows".into(),
                primary_key: vec![field_id("str_code")],
                fields: vec![
                    field(
                        "str_code",
                        "code",
                        "code",
                        RuntimeValueKind::String,
                        false,
                        false,
                    ),
                    field(
                        "str_scope",
                        "scope",
                        "scope",
                        RuntimeValueKind::String,
                        false,
                        true,
                    ),
                ],
                node_identity: None,
                live_subscriptions: None,
                classification: None,
                description: None,
                append_only: false,
                retention_purge: false,
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![],
                label_fields: vec![],
                search: None,
            },
            RuntimeCollection {
                id: CollectionId::new("typed_rows").unwrap(),
                api_type_name: "TypedRow".into(),
                api_plural_name: "TypedRows".into(),
                physical_table: "typed_point_rows".into(),
                primary_key: vec![field_id("typed_id")],
                fields: vec![
                    field(
                        "typed_id",
                        "id",
                        "id",
                        RuntimeValueKind::Integer,
                        false,
                        false,
                    ),
                    field(
                        "typed_flag",
                        "flag",
                        "flag",
                        RuntimeValueKind::Boolean,
                        false,
                        true,
                    ),
                    field(
                        "typed_score",
                        "score",
                        "score",
                        RuntimeValueKind::Float,
                        false,
                        true,
                    ),
                    field(
                        "typed_label",
                        "label",
                        "label",
                        RuntimeValueKind::String,
                        false,
                        true,
                    ),
                    field(
                        "typed_uid",
                        "uid",
                        "uid",
                        RuntimeValueKind::Uuid,
                        false,
                        true,
                    ),
                    field(
                        "typed_payload",
                        "payload",
                        "payload",
                        RuntimeValueKind::Json,
                        false,
                        false,
                    ),
                    field(
                        "typed_raw",
                        "raw",
                        "raw",
                        RuntimeValueKind::Bytes,
                        false,
                        true,
                    ),
                    field(
                        "typed_recorded_at",
                        "recorded_at",
                        "recorded_at",
                        RuntimeValueKind::DateTime,
                        false,
                        true,
                    ),
                    field(
                        "typed_amount",
                        "amount",
                        "amount",
                        RuntimeValueKind::Decimal(DecimalDef::new(10, 2).unwrap()),
                        false,
                        true,
                    ),
                    field(
                        "typed_note",
                        "note",
                        "note",
                        RuntimeValueKind::String,
                        true,
                        true,
                    ),
                ],
                node_identity: None,
                live_subscriptions: None,
                classification: None,
                description: None,
                append_only: false,
                retention_purge: false,
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![],
                label_fields: vec![],
                search: None,
            },
        ],
    }
    .validate()
    .unwrap()
}

async fn run_competing_sql(db: &Database<Backend>, sql: &str) -> graphql_orm::Result<()> {
    let mut competitor = MutationContext::begin(db, TransactionMode::Default)
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    competitor
        .execute("SET LOCAL lock_timeout = '100ms'", &[])
        .await
        .unwrap();
    // On SQL Server, `SET LOCK_TIMEOUT` inside `sp_executesql` reverts when
    // that call returns, so include it in the same batch as the competing DML.
    #[cfg(feature = "_mssql")]
    let batch = format!("SET LOCK_TIMEOUT 100; {sql}");
    #[cfg(feature = "_mssql")]
    let sql = batch.as_str();
    let result = competitor.execute(sql, &[]).await.map(|_| ());
    competitor.rollback().await.unwrap();
    result
}

fn assert_lock_denied(error: &graphql_orm::sqlx::Error) {
    let code = error.as_database_error().and_then(|db_err| db_err.code());
    #[cfg(feature = "postgres")]
    assert_eq!(code.as_deref(), Some("55P03"));
    #[cfg(feature = "_mssql")]
    assert_eq!(code.as_deref(), Some("1222"));
    #[cfg(feature = "sqlite")]
    assert_eq!(code.as_deref(), Some("5"));
}

#[cfg(any(feature = "postgres", feature = "_mssql"))]
async fn run_competing_locked_read(
    db: &Database<Backend>,
    request: &RuntimeKeyReadRequest,
    lock: RuntimeRowLockMode,
) -> Result<bool, RuntimeKeyReadError> {
    let mut competitor = MutationContext::begin(db, TransactionMode::Default)
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    competitor
        .execute("SET LOCAL lock_timeout = '100ms'", &[])
        .await
        .unwrap();
    let result = competitor
        .execute_runtime_key_exists_locked(request, lock)
        .await;
    competitor.rollback().await.unwrap();
    result
}

async fn verify_typed_scalars(
    db: &Database<Backend>,
    schema: &ValidatedRuntimeSchema,
    mode: TransactionMode,
) {
    let dialect = Backend::DIALECT;
    let typed_table = dialect.quote_identifier("typed_point_rows");
    let ddl = if cfg!(feature = "_mssql") {
        format!(
            "CREATE TABLE {typed_table} (
                [id] BIGINT NOT NULL PRIMARY KEY,
                [flag] BIT NOT NULL,
                [score] FLOAT NOT NULL,
                [label] NVARCHAR(80) NOT NULL,
                [uid] UNIQUEIDENTIFIER NOT NULL,
                [payload] NVARCHAR(MAX) NOT NULL,
                [raw] VARBINARY(64) NOT NULL,
                [recorded_at] DATETIMEOFFSET(7) NOT NULL,
                [amount] DECIMAL(10, 2) NOT NULL,
                [note] NVARCHAR(80) NULL
            )"
        )
    } else if cfg!(feature = "postgres") {
        format!(
            "CREATE TABLE {typed_table} (
                \"id\" BIGINT NOT NULL PRIMARY KEY,
                \"flag\" BOOLEAN NOT NULL,
                \"score\" DOUBLE PRECISION NOT NULL,
                \"label\" TEXT NOT NULL,
                \"uid\" UUID NOT NULL,
                \"payload\" JSONB NOT NULL,
                \"raw\" BYTEA NOT NULL,
                \"recorded_at\" TIMESTAMPTZ NOT NULL,
                \"amount\" NUMERIC(10, 2) NOT NULL,
                \"note\" TEXT NULL
            )"
        )
    } else {
        format!(
            "CREATE TABLE {typed_table} (
                \"id\" INTEGER NOT NULL PRIMARY KEY,
                \"flag\" INTEGER NOT NULL,
                \"score\" REAL NOT NULL,
                \"label\" TEXT NOT NULL,
                \"uid\" TEXT NOT NULL,
                \"payload\" TEXT NOT NULL,
                \"raw\" BLOB NOT NULL,
                \"recorded_at\" TEXT NOT NULL,
                \"amount\" INTEGER NOT NULL,
                \"note\" TEXT NULL
            )"
        )
    };

    let uid = Uuid::parse_str("12345678-1234-5678-1234-567812345678").unwrap();
    let payload = serde_json::json!({"tier": 2, "ok": true});
    let raw = vec![0xDE, 0xAD, 0xBE, 0xEF];
    let recorded_at = RuntimeDateTime::parse("2026-06-15T12:30:45.123456Z").unwrap();
    let dec_def = DecimalDef::new(10, 2).unwrap();
    let amount = parse_runtime_decimal(dec_def, "123.45").unwrap();

    let mut setup = MutationContext::begin(db, TransactionMode::StateMachine)
        .await
        .unwrap();
    setup.execute(&ddl, &[]).await.unwrap();
    let p = |i: usize| dialect.placeholder(i);
    let dt_bind = if cfg!(feature = "postgres") {
        format!("{}::timestamptz", p(8))
    } else if cfg!(feature = "_mssql") {
        format!("CONVERT(datetimeoffset(7), {}, 127)", p(8))
    } else {
        p(8)
    };
    let json_bind = if cfg!(feature = "postgres") {
        format!("{}::jsonb", p(6))
    } else {
        p(6)
    };
    let insert_sql = format!(
        "INSERT INTO {typed_table} VALUES ({}, {}, {}, {}, {}, {json_bind}, {}, {dt_bind}, {}, NULL)",
        p(1),
        p(2),
        p(3),
        p(4),
        p(5),
        p(7),
        p(9),
    );
    let insert_vals = vec![
        SqlValue::Int(10),
        SqlValue::Bool(true),
        SqlValue::Float(3.5),
        SqlValue::String("a\t".into()),
        SqlValue::Uuid(uid),
        SqlValue::Json(payload.clone()),
        SqlValue::Bytes(raw.clone()),
        SqlValue::String(recorded_at.as_str().to_owned()),
        SqlValue::Decimal(amount),
    ];
    setup.execute(&insert_sql, &insert_vals).await.unwrap();
    setup.commit_and_emit().await.unwrap();

    let coll = schema
        .resolve_collection(&CollectionId::new("typed_rows").unwrap())
        .unwrap();
    let f = |name| {
        schema
            .resolve_field(&coll, &FieldId::new(name).unwrap())
            .unwrap()
    };
    let id_f = f("typed_id");
    let flag_f = f("typed_flag");
    let score_f = f("typed_score");
    let label_f = f("typed_label");
    let uid_f = f("typed_uid");
    let payload_f = f("typed_payload");
    let raw_f = f("typed_raw");
    let dt_f = f("typed_recorded_at");
    let amount_f = f("typed_amount");
    let note_f = f("typed_note");

    let proj = schema
        .resolve_projection(
            &coll,
            &[
                flag_f.clone(),
                score_f.clone(),
                label_f.clone(),
                uid_f.clone(),
                payload_f.clone(),
                raw_f.clone(),
                dt_f.clone(),
                amount_f.clone(),
                note_f.clone(),
            ],
        )
        .unwrap();
    let key = schema
        .runtime_key(&coll, &[(id_f.clone(), RuntimeValue::Integer(10))])
        .unwrap();
    let required = if cfg!(feature = "_mssql") {
        schema
            .runtime_compare(
                &coll,
                &label_f,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String("a\t".into()),
                Default::default(),
            )
            .unwrap()
    } else {
        schema
            .runtime_compare(
                &coll,
                &label_f,
                RuntimeScalarOperator::Gt,
                RuntimeValue::String("a".into()),
                Default::default(),
            )
            .unwrap()
    };
    let req = schema
        .runtime_key_read_request(&key, &proj, &required, None, Default::default())
        .unwrap();

    let mut tx = MutationContext::begin(db, mode).await.unwrap();
    let rec = tx
        .execute_runtime_key_read_locked(&req, RuntimeRowLockMode::ForShare)
        .await
        .unwrap()
        .expect("typed row must match");
    assert_eq!(rec.value(&flag_f).unwrap(), &RuntimeValue::Boolean(true));
    assert_eq!(
        rec.value(&score_f).unwrap(),
        &RuntimeValue::Float(RuntimeFloat::new(3.5).unwrap())
    );
    assert_eq!(rec.string(&label_f).unwrap(), "a\t");
    assert_eq!(rec.value(&uid_f).unwrap(), &RuntimeValue::Uuid(uid));
    assert_eq!(rec.value(&payload_f).unwrap(), &RuntimeValue::Json(payload));
    assert_eq!(rec.value(&raw_f).unwrap(), &RuntimeValue::Bytes(raw));
    assert_eq!(
        rec.value(&dt_f).unwrap(),
        &RuntimeValue::DateTime(recorded_at)
    );
    assert_eq!(
        rec.value(&amount_f).unwrap(),
        &RuntimeValue::Decimal(amount)
    );
    assert!(matches!(
        rec.state(&note_f).unwrap(),
        RuntimeFieldState::Null
    ));
    assert!(matches!(
        rec.state(&id_f).unwrap(),
        RuntimeFieldState::Unloaded
    ));

    // Non-string range comparisons remain supported on every backend.
    let score_range = schema
        .runtime_between(
            &coll,
            &score_f,
            RuntimeValue::Float(RuntimeFloat::new(3.0).unwrap()),
            RuntimeValue::Float(RuntimeFloat::new(4.0).unwrap()),
            Default::default(),
        )
        .unwrap();
    let score_range_req = schema
        .runtime_key_read_request(&key, &proj, &score_range, None, Default::default())
        .unwrap();
    assert!(
        tx.execute_runtime_key_exists_locked(&score_range_req, RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );

    // String range ordering on SQLite/PostgreSQL vs explicit refusal on SQL Server.
    let lt_filter = schema
        .runtime_compare(
            &coll,
            &label_f,
            RuntimeScalarOperator::Lt,
            RuntimeValue::String("a".into()),
            Default::default(),
        )
        .unwrap();
    let lt_req = schema
        .runtime_key_read_request(&key, &proj, &lt_filter, None, Default::default())
        .unwrap();
    #[cfg(not(feature = "_mssql"))]
    assert!(
        !tx.execute_runtime_key_exists_locked(&lt_req, RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );
    #[cfg(feature = "_mssql")]
    {
        for range_pred in [
            lt_filter,
            schema
                .runtime_compare(
                    &coll,
                    &label_f,
                    RuntimeScalarOperator::Lte,
                    RuntimeValue::String("z".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_compare(
                    &coll,
                    &label_f,
                    RuntimeScalarOperator::Gt,
                    RuntimeValue::String("a".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_compare(
                    &coll,
                    &label_f,
                    RuntimeScalarOperator::Gte,
                    RuntimeValue::String("a".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_between(
                    &coll,
                    &label_f,
                    RuntimeValue::String("a".into()),
                    RuntimeValue::String("z".into()),
                    Default::default(),
                )
                .unwrap(),
        ] {
            let range_req = schema
                .runtime_key_read_request(&key, &proj, &range_pred, None, Default::default())
                .unwrap();
            assert_eq!(
                tx.execute_runtime_key_exists_locked(&range_req, RuntimeRowLockMode::ForShare)
                    .await
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );
            assert_eq!(
                tx.execute_runtime_key_read_locked(&range_req, RuntimeRowLockMode::ForShare)
                    .await
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );
        }
        let _ = lt_req;
    }
    tx.rollback().await.unwrap();
}

#[cfg(feature = "_mssql")]
#[tokio::test]
#[ignore = "requires an owned database"]
async fn mssql_sc_collation_and_string_relation_lock_scope() {
    let mut owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    let db = Database::<Backend>::new(
        graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(&owned.connection_string)
            .await
            .unwrap(),
    );
    let field_id = |name| FieldId::new(name).unwrap();
    let rel_schema = RuntimeSchema {
        repository_only: true,
        format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
        collections: vec![
            RuntimeCollection {
                id: CollectionId::new("sc_rows").unwrap(),
                api_type_name: "ScRow".into(),
                api_plural_name: "ScRows".into(),
                physical_table: "sc_text_rows".into(),
                primary_key: vec![field_id("sc_id")],
                fields: vec![
                    field("sc_id", "id", "id", RuntimeValueKind::Integer, false, true),
                    field(
                        "sc_label",
                        "label",
                        "label",
                        RuntimeValueKind::String,
                        false,
                        true,
                    ),
                ],
                node_identity: None,
                live_subscriptions: None,
                classification: None,
                description: None,
                append_only: false,
                retention_purge: false,
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![],
                label_fields: vec![],
                search: None,
            },
            RuntimeCollection {
                id: CollectionId::new("rel_parents").unwrap(),
                api_type_name: "RelParent".into(),
                api_plural_name: "RelParents".into(),
                physical_table: "rel_lock_parents".into(),
                primary_key: vec![field_id("rel_parent_code")],
                fields: vec![
                    field(
                        "rel_parent_code",
                        "code",
                        "code",
                        RuntimeValueKind::String,
                        false,
                        false,
                    ),
                    field(
                        "rel_parent_scope",
                        "scope",
                        "scope",
                        RuntimeValueKind::String,
                        false,
                        true,
                    ),
                ],
                node_identity: None,
                live_subscriptions: None,
                classification: None,
                description: None,
                append_only: false,
                retention_purge: false,
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![],
                label_fields: vec![],
                search: None,
            },
            RuntimeCollection {
                id: CollectionId::new("rel_children").unwrap(),
                api_type_name: "RelChild".into(),
                api_plural_name: "RelChildren".into(),
                physical_table: "rel_lock_children".into(),
                primary_key: vec![field_id("rel_child_id")],
                fields: vec![
                    field(
                        "rel_child_id",
                        "id",
                        "id",
                        RuntimeValueKind::Integer,
                        false,
                        false,
                    ),
                    field(
                        "rel_child_parent",
                        "parent_code",
                        "parent_code",
                        RuntimeValueKind::String,
                        false,
                        false,
                    ),
                ],
                node_identity: None,
                live_subscriptions: None,
                classification: None,
                description: None,
                append_only: false,
                retention_purge: false,
                relations: vec![RuntimeRelation {
                    id: RelationId::new("parent").unwrap(),
                    api_name: "parent".into(),
                    target: CollectionId::new("rel_parents").unwrap(),
                    key_pairs: vec![RelationKeyPair {
                        source: field_id("rel_child_parent"),
                        target: field_id("rel_parent_code"),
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
            },
        ],
    }
    .validate()
    .unwrap();

    // 1. StateMachine relation-correlated read on string keys must seek the parent index
    // and must NOT block a concurrent update to an unrelated parent row ('p1').
    let mut rel_setup = MutationContext::begin(&db, TransactionMode::Default)
        .await
        .unwrap();
    rel_setup
        .execute(
            "CREATE TABLE [rel_lock_parents] ([code] NVARCHAR(40) NOT NULL PRIMARY KEY, [scope] NVARCHAR(40) NOT NULL)",
            &[],
        )
        .await
        .unwrap();
    rel_setup
        .execute(
            "CREATE TABLE [rel_lock_children] ([id] BIGINT NOT NULL PRIMARY KEY, [parent_code] NVARCHAR(40) NOT NULL)",
            &[],
        )
        .await
        .unwrap();
    rel_setup
        .execute(
            "WITH n AS (SELECT TOP (5000) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS i FROM sys.all_objects a CROSS JOIN sys.all_objects b) \
             INSERT INTO [rel_lock_parents] SELECT CONCAT('p', i), 'north' FROM n",
            &[],
        )
        .await
        .unwrap();
    rel_setup
        .execute(
            "INSERT INTO [rel_lock_children] VALUES (1, 'p999'), (2, 'P999'), (3, 'p999 ')",
            &[],
        )
        .await
        .unwrap();
    rel_setup.commit_and_emit().await.unwrap();
    owned_mssql::execute_batch(
        &owned.connection_string,
        "UPDATE STATISTICS [rel_lock_parents] WITH FULLSCAN",
    )
    .await
    .unwrap();

    let rel_parents = rel_schema
        .resolve_collection(&CollectionId::new("rel_parents").unwrap())
        .unwrap();
    let rel_parent_scope = rel_schema
        .resolve_field(&rel_parents, &FieldId::new("rel_parent_scope").unwrap())
        .unwrap();
    let rel_children = rel_schema
        .resolve_collection(&CollectionId::new("rel_children").unwrap())
        .unwrap();
    let rel_child_id = rel_schema
        .resolve_field(&rel_children, &FieldId::new("rel_child_id").unwrap())
        .unwrap();
    let rel_parent = rel_schema
        .resolve_relation(&rel_children, &RelationId::new("parent").unwrap())
        .unwrap();
    let north = rel_schema
        .runtime_compare(
            &rel_parents,
            &rel_parent_scope,
            RuntimeScalarOperator::Eq,
            RuntimeValue::String("north".into()),
            Default::default(),
        )
        .unwrap();
    let rel_pred = rel_schema
        .runtime_relation_filter(
            &rel_children,
            &rel_parent,
            RuntimeRelationQuantifier::Is,
            Some(north),
            None,
            Default::default(),
        )
        .unwrap();
    let rel_child_proj = rel_schema
        .resolve_projection(&rel_children, std::slice::from_ref(&rel_child_id))
        .unwrap();
    let child_req = |id: i64| {
        let key = rel_schema
            .runtime_key(
                &rel_children,
                &[(rel_child_id.clone(), RuntimeValue::Integer(id))],
            )
            .unwrap();
        rel_schema
            .runtime_key_read_request(&key, &rel_child_proj, &rel_pred, None, Default::default())
            .unwrap()
    };

    let mut tx = MutationContext::begin(&db, TransactionMode::StateMachine)
        .await
        .unwrap();
    assert!(
        tx.execute_runtime_key_exists_locked(&child_req(1), RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );
    // Exact BIN2 correlation rejects case and trailing-space mismatches.
    assert!(
        !tx.execute_runtime_key_exists_locked(&child_req(2), RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );
    assert!(
        !tx.execute_runtime_key_exists_locked(&child_req(3), RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );
    // Concurrent update of unrelated parent 'p1' must not be blocked by range locks.
    let mut competitor = MutationContext::begin(&db, TransactionMode::Default)
        .await
        .unwrap();
    let unrelated_update = tokio::time::timeout(
        Duration::from_secs(10),
        competitor.execute(
            "SET LOCK_TIMEOUT 200; UPDATE [rel_lock_parents] SET [scope] = 'south' WHERE [code] = 'p1'",
            &[],
        ),
    )
    .await
    .unwrap();
    assert!(
        unrelated_update.is_ok(),
        "StateMachine string relation read must not block unrelated parent 'p1': {:?}",
        unrelated_update.err()
    );
    competitor.rollback().await.unwrap();
    tx.rollback().await.unwrap();

    // 2. Supplementary-character (_SC) database default collation: exact equality,
    // membership, and pattern operators must stay exact while string ranges are refused.
    let db_name = owned
        .connection_string
        .split(';')
        .find_map(|part| part.strip_prefix("database="))
        .expect("owned SQL Server connection string includes database=");
    let master_conn = owned
        .connection_string
        .replace(&format!("database={db_name}"), "database=master");
    owned_mssql::execute_batch(
        &master_conn,
        "CREATE DATABASE [locked_point_read_sc] COLLATE Latin1_General_100_CI_AS_SC",
    )
    .await
    .unwrap();
    let sc_conn = owned.connection_string.replace(
        &format!("database={db_name}"),
        "database=locked_point_read_sc",
    );
    let sc_pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(&sc_conn)
        .await
        .unwrap();
    let _ = sc_pool.install_restore_marker().await;
    let sc_db = Database::<Backend>::new(sc_pool);

    let mut sc_setup = MutationContext::begin(&sc_db, TransactionMode::Default)
        .await
        .unwrap();
    sc_setup
        .execute(
            "CREATE TABLE [sc_text_rows] ([id] BIGINT NOT NULL PRIMARY KEY, [label] NVARCHAR(80) NOT NULL)",
            &[],
        )
        .await
        .unwrap();
    for (id, label) in [
        (1i64, "\u{1F600}"),
        (2, "\u{1F600}\tz"),
        (3, "\u{1F600} "),
        (4, "\u{FFFD}"),
        (5, "x\u{1F600}y"),
    ] {
        sc_setup
            .execute(
                "INSERT INTO [sc_text_rows] VALUES (@P1, @P2)",
                &[SqlValue::Int(id), SqlValue::String(label.into())],
            )
            .await
            .unwrap();
    }
    sc_setup.commit_and_emit().await.unwrap();

    let sc_rows = rel_schema
        .resolve_collection(&CollectionId::new("sc_rows").unwrap())
        .unwrap();
    let sc_id = rel_schema
        .resolve_field(&sc_rows, &FieldId::new("sc_id").unwrap())
        .unwrap();
    let sc_label = rel_schema
        .resolve_field(&sc_rows, &FieldId::new("sc_label").unwrap())
        .unwrap();
    let sc_proj = rel_schema
        .resolve_projection(&sc_rows, std::slice::from_ref(&sc_label))
        .unwrap();
    let sc_req = |id: i64, pred: &RuntimePredicate| {
        let key = rel_schema
            .runtime_key(&sc_rows, &[(sc_id.clone(), RuntimeValue::Integer(id))])
            .unwrap();
        rel_schema
            .runtime_key_read_request(&key, &sc_proj, pred, None, Default::default())
            .unwrap()
    };

    let mut sc_tx = MutationContext::begin(&sc_db, TransactionMode::Default)
        .await
        .unwrap();
    for (id, op, operand, expected) in [
        (1, RuntimeScalarOperator::Eq, "\u{1F600}", true),
        (1, RuntimeScalarOperator::Eq, "\u{1F600} ", false),
        (1, RuntimeScalarOperator::Eq, "\u{FFFD}", false),
        (3, RuntimeScalarOperator::Eq, "\u{1F600} ", true),
        (3, RuntimeScalarOperator::Eq, "\u{1F600}", false),
        (4, RuntimeScalarOperator::Eq, "\u{FFFD}", true),
        (1, RuntimeScalarOperator::Ne, "\u{1F600} ", true),
        (5, RuntimeScalarOperator::Contains, "\u{1F600}", true),
        (5, RuntimeScalarOperator::Contains, "\u{FFFD}", false),
        (2, RuntimeScalarOperator::StartsWith, "\u{1F600}", true),
        (2, RuntimeScalarOperator::StartsWith, "\u{1F600} ", false),
        (1, RuntimeScalarOperator::EndsWith, "\u{1F600}", true),
        (1, RuntimeScalarOperator::EndsWith, "\u{1F600} ", false),
        (2, RuntimeScalarOperator::EndsWith, "\tz", true),
        (2, RuntimeScalarOperator::EndsWith, "\u{1F600}", false),
    ] {
        let pred = rel_schema
            .runtime_compare(
                &sc_rows,
                &sc_label,
                op,
                RuntimeValue::String(operand.into()),
                Default::default(),
            )
            .unwrap();
        assert_eq!(
            sc_tx
                .execute_runtime_key_exists_locked(&sc_req(id, &pred), RuntimeRowLockMode::ForShare)
                .await
                .unwrap(),
            expected,
            "unexpected _SC result for id={id} op={op:?} operand={operand:?}"
        );
    }
    let in_pred = rel_schema
        .runtime_list(
            &sc_rows,
            &sc_label,
            RuntimeListOperator::In,
            vec![
                RuntimeValue::String("\u{1F600}".into()),
                RuntimeValue::String("\u{FFFD}".into()),
            ],
            Default::default(),
        )
        .unwrap();
    assert!(
        sc_tx
            .execute_runtime_key_exists_locked(&sc_req(1, &in_pred), RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );
    assert!(
        !sc_tx
            .execute_runtime_key_exists_locked(&sc_req(3, &in_pred), RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );
    let range_pred = rel_schema
        .runtime_compare(
            &sc_rows,
            &sc_label,
            RuntimeScalarOperator::Lt,
            RuntimeValue::String("\u{1F600}\tz".into()),
            Default::default(),
        )
        .unwrap();
    assert_eq!(
        sc_tx
            .execute_runtime_key_exists_locked(
                &sc_req(1, &range_pred),
                RuntimeRowLockMode::ForShare
            )
            .await
            .unwrap_err()
            .code(),
        RuntimeKeyReadErrorCode::InvalidPredicate,
    );
    sc_tx.rollback().await.unwrap();
    drop(sc_db);
    drop(db);
    owned.cleanup().unwrap();
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
async fn verify_runtime_write_authority_locks_and_denies(db: &Database<Backend>) {
    let field_id = |name| FieldId::new(name).unwrap();
    let auth_schema = Arc::new(
        RuntimeSchema {
            format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
            repository_only: true,
            collections: vec![
                RuntimeCollection {
                    id: CollectionId::new("auth_parents").unwrap(),
                    api_type_name: "AuthParent".into(),
                    api_plural_name: "AuthParents".into(),
                    physical_table: "auth_parents".into(),
                    primary_key: vec![field_id("auth_parent_id")],
                    fields: vec![
                        field(
                            "auth_parent_id",
                            "id",
                            "id",
                            RuntimeValueKind::Integer,
                            false,
                            false,
                        ),
                        field(
                            "auth_parent_scope",
                            "scope",
                            "scope",
                            RuntimeValueKind::String,
                            false,
                            true,
                        ),
                    ],
                    node_identity: None,
                    live_subscriptions: None,
                    classification: None,
                    description: None,
                    append_only: false,
                    retention_purge: false,
                    relations: vec![],
                    indexes: vec![],
                    composite_unique: vec![],
                    default_order: vec![],
                    label_fields: vec![],
                    search: None,
                },
                RuntimeCollection {
                    id: CollectionId::new("auth_children").unwrap(),
                    api_type_name: "AuthChild".into(),
                    api_plural_name: "AuthChildren".into(),
                    physical_table: "auth_children".into(),
                    primary_key: vec![field_id("auth_child_id")],
                    fields: vec![
                        field(
                            "auth_child_id",
                            "id",
                            "id",
                            RuntimeValueKind::Integer,
                            false,
                            false,
                        ),
                        field(
                            "auth_child_parent_id",
                            "parent_id",
                            "parent_id",
                            RuntimeValueKind::Integer,
                            false,
                            false,
                        ),
                        field(
                            "auth_child_label",
                            "label",
                            "label",
                            RuntimeValueKind::String,
                            false,
                            true,
                        ),
                    ],
                    node_identity: None,
                    live_subscriptions: None,
                    classification: None,
                    description: None,
                    append_only: false,
                    retention_purge: false,
                    relations: vec![],
                    indexes: vec![],
                    composite_unique: vec![],
                    default_order: vec![],
                    label_fields: vec![],
                    search: None,
                },
            ],
        }
        .validate()
        .unwrap(),
    );
    let target = auth_schema
        .physical_schema::<Backend>(Default::default())
        .unwrap();
    let ownership = ManagedTableSet::new(["auth_parents".into(), "auth_children".into()]).unwrap();
    let plan = db
        .schema()
        .plan_owned_migration(
            "init_auth_lock",
            "locked point read authority test",
            &target,
            &ownership,
            PlanOptions::strict(),
        )
        .await
        .unwrap();
    db.schema()
        .apply_owned_migration(&plan, ApplyOptions::default())
        .await
        .unwrap();
    let environment = db
        .schema()
        .runtime_mutation_environment(auth_schema.clone(), &target, &ownership)
        .await
        .unwrap();

    let mut seed = MutationContext::begin(db, TransactionMode::StateMachine)
        .await
        .unwrap();
    seed.execute(
        "INSERT INTO \"auth_parents\" (\"id\", \"scope\") VALUES (1, 'north'), (2, 'south')",
        &[],
    )
    .await
    .unwrap();
    seed.commit_and_emit().await.unwrap();

    struct ParentScopeAuthority {
        schema: Arc<ValidatedRuntimeSchema>,
        allowed_scope: String,
    }
    impl RuntimeWriteAuthority<Backend> for ParentScopeAuthority {
        fn authorize_intent<'a>(
            &'a self,
            check: RuntimeWriteIntent<'a>,
            tx: &'a mut MutationContext<'_, Backend>,
        ) -> BoxFuture<'a, Result<RuntimeWriteGrant, RuntimeMutationError>> {
            Box::pin(async move {
                let parents = self
                    .schema
                    .resolve_collection(&CollectionId::new("auth_parents").unwrap())
                    .unwrap();
                let p_id = self
                    .schema
                    .resolve_field(&parents, &FieldId::new("auth_parent_id").unwrap())
                    .unwrap();
                let p_scope = self
                    .schema
                    .resolve_field(&parents, &FieldId::new("auth_parent_scope").unwrap())
                    .unwrap();
                let parent_id_val = check
                    .fields()
                    .iter()
                    .find(|(f, _)| f.id().as_str() == "auth_child_parent_id")
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| RuntimeMutationError::new(RuntimeMutationErrorCode::Denied))?;
                let key = self
                    .schema
                    .runtime_key(&parents, &[(p_id, parent_id_val)])?;
                let proj = self
                    .schema
                    .resolve_projection(&parents, std::slice::from_ref(&p_scope))
                    .unwrap();
                let req_row = self
                    .schema
                    .runtime_compare(
                        &parents,
                        &p_scope,
                        RuntimeScalarOperator::Eq,
                        RuntimeValue::String(self.allowed_scope.clone()),
                        Default::default(),
                    )
                    .unwrap();
                let read_req = self
                    .schema
                    .runtime_key_read_request(&key, &proj, &req_row, None, Default::default())
                    .map_err(|e| {
                        RuntimeMutationError::new(RuntimeMutationErrorCode::Denied).with_source(e)
                    })?;
                let parent = tx
                    .execute_runtime_key_read_locked(&read_req, RuntimeRowLockMode::ForShare)
                    .await
                    .map_err(|e| {
                        RuntimeMutationError::new(RuntimeMutationErrorCode::DatabaseFailed)
                            .with_source(e)
                    })?;
                if parent.is_none() {
                    return Err(RuntimeMutationError::new(RuntimeMutationErrorCode::Denied));
                }
                let child_id = self
                    .schema
                    .resolve_field(check.collection(), &FieldId::new("auth_child_id").unwrap())
                    .unwrap();
                let grant_proj = self
                    .schema
                    .resolve_projection(check.collection(), &[child_id])
                    .unwrap();
                RuntimeWriteGrant::new(grant_proj, None)
            })
        }
        fn authorize_preimage<'a>(
            &'a self,
            _: RuntimePreimageCheck<'a>,
            _: &'a mut MutationContext<'_, Backend>,
        ) -> BoxFuture<'a, Result<(), RuntimeMutationError>> {
            Box::pin(async { Ok(()) })
        }
        fn authorize_result<'a>(
            &'a self,
            _: RuntimeResultCheck<'a>,
            _: &'a mut MutationContext<'_, Backend>,
        ) -> BoxFuture<'a, Result<RuntimeReturnGrant, RuntimeMutationError>> {
            Box::pin(async { Ok(RuntimeReturnGrant::new(None)) })
        }
    }

    let authority = ParentScopeAuthority {
        schema: auth_schema.clone(),
        allowed_scope: "north".into(),
    };
    let children = auth_schema
        .resolve_collection(&CollectionId::new("auth_children").unwrap())
        .unwrap();
    let c_id = auth_schema
        .resolve_field(&children, &FieldId::new("auth_child_id").unwrap())
        .unwrap();
    let c_parent = auth_schema
        .resolve_field(&children, &FieldId::new("auth_child_parent_id").unwrap())
        .unwrap();
    let c_label = auth_schema
        .resolve_field(&children, &FieldId::new("auth_child_label").unwrap())
        .unwrap();

    // Parent 2 is in 'south' -> authority denies the write before persisting any child row.
    let denied_req = auth_schema
        .runtime_create_request(
            &children,
            &[
                (c_id.clone(), RuntimeValue::Integer(101)),
                (c_parent.clone(), RuntimeValue::Integer(2)),
                (c_label.clone(), RuntimeValue::String("blocked".into())),
            ],
            None,
            Default::default(),
        )
        .unwrap();
    let mut tx = MutationContext::begin(db, TransactionMode::StateMachine)
        .await
        .unwrap();
    let err = tx
        .mutate_runtime(&environment, &denied_req, &authority)
        .await
        .unwrap_err();
    assert_eq!(err.code(), RuntimeMutationErrorCode::Denied);
    tx.rollback().await.unwrap();

    // Parent 1 is in 'north' -> authority locks parent 1 ForShare inside the child's write tx.
    let allowed_req = auth_schema
        .runtime_create_request(
            &children,
            &[
                (c_id, RuntimeValue::Integer(102)),
                (c_parent, RuntimeValue::Integer(1)),
                (c_label, RuntimeValue::String("admitted".into())),
            ],
            None,
            Default::default(),
        )
        .unwrap();
    let mut tx = MutationContext::begin(db, TransactionMode::StateMachine)
        .await
        .unwrap();
    tx.mutate_runtime(&environment, &allowed_req, &authority)
        .await
        .unwrap();

    // While the child mutation transaction is uncommitted, parent 1 cannot be moved out of scope.
    let move_parent = "UPDATE \"auth_parents\" SET \"scope\" = 'south' WHERE \"id\" = 1";
    let denied_move =
        tokio::time::timeout(Duration::from_secs(10), run_competing_sql(db, move_parent))
            .await
            .unwrap()
            .unwrap_err();
    assert_lock_denied(&denied_move);
    tx.commit_and_emit().await.unwrap();

    // After commit, the lock is released and a competing update can proceed.
    run_competing_sql(db, move_parent).await.unwrap();
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires an owned database"
)]
async fn locked_reads_are_projected_scoped_and_held_until_transaction_end() {
    #[cfg(feature = "sqlite")]
    let path =
        std::env::temp_dir().join(format!("graphql-orm-locked-read-{}.sqlite", Uuid::new_v4()));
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
    #[cfg(feature = "_mssql")]
    let mut owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    #[cfg(feature = "_mssql")]
    let db = Database::<Backend>::new(
        graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(&owned.connection_string)
            .await
            .unwrap(),
    );
    #[cfg(feature = "_mssql")]
    let fast_lock_db = Database::<Backend>::new(
        graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable_with(
            &owned.connection_string,
            graphql_orm::db::mssql::MssqlPoolOptions::default()
                .query_timeout(Some(Duration::from_millis(300))),
        )
        .await
        .unwrap(),
    );
    #[cfg(feature = "postgres")]
    let fast_lock_db = db.clone();

    let dialect = Backend::DIALECT;
    let table = dialect.quote_identifier("order");
    let id = dialect.quote_identifier("id");
    let scope = dialect.quote_identifier("select");
    let child_table = dialect.quote_identifier("child_items");
    let parent_id_col = dialect.quote_identifier("parent_id");
    let title_col = dialect.quote_identifier("title");
    let str_table = dialect.quote_identifier("string_key_rows");
    let code_col = dialect.quote_identifier("code");
    let scope_col = dialect.quote_identifier("scope");
    let text_type = if cfg!(feature = "_mssql") {
        "NVARCHAR(80)"
    } else {
        "TEXT"
    };
    let mut setup = MutationContext::begin(&db, TransactionMode::StateMachine)
        .await
        .unwrap();
    setup
        .execute(
            &format!("CREATE TABLE {table} ({id} BIGINT NOT NULL PRIMARY KEY, {scope} {text_type} NOT NULL)"),
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            &format!("INSERT INTO {table} VALUES (1, 'north'), (2, 'south')"),
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            &format!(
                "CREATE TABLE {child_table} ({id} BIGINT NOT NULL PRIMARY KEY, {parent_id_col} BIGINT NOT NULL, {title_col} {text_type} NOT NULL)"
            ),
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            &format!(
                "INSERT INTO {child_table} VALUES (10, 1, 'child-north'), (20, 2, 'child-south')"
            ),
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            &format!(
                "CREATE TABLE {str_table} ({code_col} {text_type} NOT NULL PRIMARY KEY, {scope_col} {text_type} NOT NULL)"
            ),
            &[],
        )
        .await
        .unwrap();
    setup
        .execute(
            &format!("INSERT INTO {str_table} VALUES ('alpha', 'north'), ('beta', 'south')"),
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
        (RuntimeScalarOperator::Contains, "north ", false),
        (RuntimeScalarOperator::Contains, "%", false),
        (RuntimeScalarOperator::Contains, "", true),
        (RuntimeScalarOperator::StartsWith, "Nor", false),
        (RuntimeScalarOperator::StartsWith, "north ", false),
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

    // Relation predicate whose source foreign key (`parent_id`) is non-filterable.
    let children = schema
        .resolve_collection(&CollectionId::new("children").unwrap())
        .unwrap();
    let child_id = schema
        .resolve_field(&children, &FieldId::new("child_id").unwrap())
        .unwrap();
    let child_title = schema
        .resolve_field(&children, &FieldId::new("child_title").unwrap())
        .unwrap();
    let child_parent_rel = schema
        .resolve_relation(&children, &RelationId::new("parent").unwrap())
        .unwrap();
    let child_proj = schema
        .resolve_projection(&children, std::slice::from_ref(&child_title))
        .unwrap();
    let child_parent_north = schema
        .runtime_relation_filter(
            &children,
            &child_parent_rel,
            RuntimeRelationQuantifier::Is,
            Some(scope_filter("north")),
            Some(scope_filter("north")),
            Default::default(),
        )
        .unwrap();
    let child_10_key = schema
        .runtime_key(&children, &[(child_id.clone(), RuntimeValue::Integer(10))])
        .unwrap();
    let child_20_key = schema
        .runtime_key(&children, &[(child_id, RuntimeValue::Integer(20))])
        .unwrap();
    let child_10_req = schema
        .runtime_key_read_request(
            &child_10_key,
            &child_proj,
            &child_parent_north,
            None,
            Default::default(),
        )
        .unwrap();
    let child_20_req = schema
        .runtime_key_read_request(
            &child_20_key,
            &child_proj,
            &child_parent_north,
            None,
            Default::default(),
        )
        .unwrap();
    assert_eq!(
        tx.execute_runtime_key_read_locked(&child_10_req, RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
            .unwrap()
            .string(&child_title)
            .unwrap(),
        "child-north"
    );
    assert!(
        !tx.execute_runtime_key_exists_locked(&child_20_req, RuntimeRowLockMode::ForShare)
            .await
            .unwrap()
    );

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

    let update_row_1 = format!("UPDATE {table} SET {scope} = 'moved' WHERE {id} = 1");
    let denied = tokio::time::timeout(
        Duration::from_secs(10),
        run_competing_sql(&db, &update_row_1),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_lock_denied(&denied);

    // On PostgreSQL and SQL Server, ForShare permits concurrent ForShare.
    #[cfg(any(feature = "postgres", feature = "_mssql"))]
    {
        assert!(
            run_competing_locked_read(&fast_lock_db, &matching, RuntimeRowLockMode::ForShare)
                .await
                .unwrap()
        );
        // On PostgreSQL, FOR UPDATE conflicts with FOR SHARE; on SQL Server, S and U locks are compatible until write.
        #[cfg(feature = "postgres")]
        {
            let denied_for_update = tokio::time::timeout(
                Duration::from_secs(10),
                run_competing_locked_read(&fast_lock_db, &matching, RuntimeRowLockMode::ForUpdate),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(
                denied_for_update.code(),
                RuntimeKeyReadErrorCode::BackendFailure
            );
        }
    }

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

    run_competing_sql(&db, &update_row_1).await.unwrap();

    // ForUpdate blocks both competing UPDATE and competing ForUpdate (and ForShare on PG).
    #[cfg(any(feature = "postgres", feature = "_mssql"))]
    {
        let mut tx = MutationContext::begin(&db, TransactionMode::Default)
            .await
            .unwrap();
        assert!(
            tx.execute_runtime_key_exists_locked(&matching, RuntimeRowLockMode::ForUpdate)
                .await
                .unwrap()
        );
        let denied_update = tokio::time::timeout(
            Duration::from_secs(10),
            run_competing_sql(&db, &update_row_1),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_lock_denied(&denied_update);
        // Row-level lock on row 1 leaves unrelated row 2 updatable.
        let update_row_2 = format!("UPDATE {table} SET {scope} = 'south-2' WHERE {id} = 2");
        run_competing_sql(&db, &update_row_2).await.unwrap();
        let denied_for_update = tokio::time::timeout(
            Duration::from_secs(10),
            run_competing_locked_read(&fast_lock_db, &matching, RuntimeRowLockMode::ForUpdate),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(
            denied_for_update.code(),
            RuntimeKeyReadErrorCode::BackendFailure
        );
        #[cfg(feature = "postgres")]
        {
            let denied_for_share = tokio::time::timeout(
                Duration::from_secs(10),
                run_competing_locked_read(&fast_lock_db, &matching, RuntimeRowLockMode::ForShare),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(
                denied_for_share.code(),
                RuntimeKeyReadErrorCode::BackendFailure
            );
        }
        tx.rollback().await.unwrap();

        // String-PK row lock seeks the index so unrelated row 'beta' remains updatable.
        let str_coll = schema
            .resolve_collection(&CollectionId::new("string_keys").unwrap())
            .unwrap();
        let str_code = schema
            .resolve_field(&str_coll, &FieldId::new("str_code").unwrap())
            .unwrap();
        let str_scope = schema
            .resolve_field(&str_coll, &FieldId::new("str_scope").unwrap())
            .unwrap();
        let alpha_key = schema
            .runtime_key(
                &str_coll,
                &[(str_code, RuntimeValue::String("alpha".into()))],
            )
            .unwrap();
        let str_proj = schema
            .resolve_projection(&str_coll, std::slice::from_ref(&str_scope))
            .unwrap();
        let str_req_row = schema
            .runtime_compare(
                &str_coll,
                &str_scope,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String("north".into()),
                Default::default(),
            )
            .unwrap();
        let alpha_req = schema
            .runtime_key_read_request(
                &alpha_key,
                &str_proj,
                &str_req_row,
                None,
                Default::default(),
            )
            .unwrap();
        let mut tx = MutationContext::begin(&db, TransactionMode::Default)
            .await
            .unwrap();
        assert!(
            tx.execute_runtime_key_exists_locked(&alpha_req, RuntimeRowLockMode::ForShare)
                .await
                .unwrap()
        );
        let denied_alpha = tokio::time::timeout(
            Duration::from_secs(10),
            run_competing_sql(
                &db,
                &format!("UPDATE {str_table} SET {scope_col} = 'moved' WHERE {code_col} = 'alpha'"),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_lock_denied(&denied_alpha);
        run_competing_sql(
            &db,
            &format!("UPDATE {str_table} SET {scope_col} = 'moved' WHERE {code_col} = 'beta'"),
        )
        .await
        .unwrap();
        tx.rollback().await.unwrap();
    }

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
        // ForKeyShare protects identity: permits a non-key update, but blocks DELETE.
        run_competing_sql(&db, &update_row_1).await.unwrap();
        let delete_row_1 = format!("DELETE FROM {table} WHERE {id} = 1");
        let denied_delete = tokio::time::timeout(
            Duration::from_secs(10),
            run_competing_sql(&db, &delete_row_1),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_lock_denied(&denied_delete);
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

    verify_typed_scalars(&db, &schema, mode).await;

    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    verify_runtime_write_authority_locks_and_denies(&db).await;

    #[cfg(feature = "sqlite")]
    {
        db.pool().close().await;
        std::fs::remove_file(path).unwrap();
    }
    #[cfg(any(feature = "postgres", feature = "_mssql"))]
    {
        drop(fast_lock_db);
        drop(db);
        owned.cleanup().unwrap();
    }
}
