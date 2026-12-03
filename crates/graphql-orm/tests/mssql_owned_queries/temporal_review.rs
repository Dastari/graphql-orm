use super::owned_mssql::{OwnedSqlServer, execute_batch};
use graphql_orm::db::mssql::{MssqlPool, MssqlPoolOptions};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{MutationContext, MutationEvent, MutationHook, MutationPhase};
use graphql_orm::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

async fn open_pool(server: &OwnedSqlServer) -> graphql_orm::Result<MssqlPool> {
    MssqlPool::connect_ado_external_writable_with(
        &server.connection_string,
        MssqlPoolOptions::new().query_timeout(Some(std::time::Duration::from_secs(15))),
    )
    .await
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "RangeRecords",
    schema_policy = "external_writable",
    upsert = "id"
)]
struct RangeRecord {
    #[primary_key]
    #[sortable]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[graphql_orm(mssql_type = "DATETIME")]
    stamp: String,
    #[graphql_orm(mssql_type = "SMALLDATETIME")]
    minute_stamp: String,
}

struct RequestStamp;
impl PrincipalKeyBinding for RequestStamp {
    type Key = String;
    fn bind(ctx: &async_graphql::Context<'_>) -> async_graphql::Result<String> {
        Ok(ctx.auth_subject()?.id)
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "BoundRecords",
    schema_policy = "external_writable",
    upsert = "stamp",
    upsert_bound_key(field = "stamp", binding = "RequestStamp"),
    mutation_shapes = "upsert"
)]
struct BoundRecord {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(private, mssql_type = "DATETIME")]
    #[unique]
    stamp: String,
    label: String,
}

schema_roots! {
    backend: "mssql", schema_policy: "external_writable",
    query_custom_ops: [], entities: [RangeRecord, BoundRecord],
}

struct Hook(Arc<AtomicUsize>);
impl MutationHook<MssqlBackend> for Hook {
    fn on_mutation<'a>(
        &'a self,
        _request: Option<&'a async_graphql::Context<'_>>,
        ctx: &'a mut MutationContext<'_, MssqlBackend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.entity_name == "RangeRecord" && event.phase == MutationPhase::Before {
                ctx.execute("INSERT INTO HookAudit (event_id) VALUES (1)", &[])
                    .await
                    .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
    }
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn range_validation_precedes_before_hooks_and_sql() -> Result<(), Box<dyn std::error::Error>>
{
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        "CREATE TABLE RangeRecords (id nvarchar(64) PRIMARY KEY, stamp datetime NOT NULL, minute_stamp smalldatetime NOT NULL);
         CREATE TABLE HookAudit (event_id int NOT NULL);
         INSERT INTO RangeRecords VALUES ('existing', '20260409', '20260409');",
    ).await?;
    let pool = open_pool(&server).await?;
    let mut database = Database::<MssqlBackend>::builder(pool.clone())
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    let calls = Arc::new(AtomicUsize::new(0));
    database.set_mutation_hook(Hook(calls.clone()));
    let schema = schema_builder(database).finish();
    let mut failures = Vec::new();
    for (field, invalid) in [
        ("stamp", "1752-12-31T23:59:59.997"),
        ("stamp", "9999-12-31T23:59:59.999"),
        ("minuteStamp", "1899-12-31T23:59:29"),
        ("minuteStamp", "2079-06-06T23:59:30"),
    ] {
        let (stamp, minute_stamp) = if field == "stamp" {
            (invalid, "1900-01-01")
        } else {
            ("1753-01-01", invalid)
        };
        for mutation in [
            format!(
                r#"createRangeRecord(input: {{ id: "new", stamp: "{stamp}", minuteStamp: "{minute_stamp}" }})"#
            ),
            format!(r#"updateRangeRecord(id: "existing", input: {{ {field}: "{invalid}" }})"#),
            format!(
                r#"upsertRangeRecord(input: {{ id: "existing", stamp: "{stamp}", minuteStamp: "{minute_stamp}" }})"#
            ),
        ] {
            let response = schema
                .execute(
                    async_graphql::Request::new(format!("mutation {{ {mutation} {{ success }} }}"))
                        .data(AuthSubject::new("reviewer")),
                )
                .await;
            if !response.errors.first().is_some_and(|error| {
                error.extensions.as_ref().and_then(|ext| ext.get("code"))
                    == Some(&async_graphql::Value::from("INVALID_INPUT"))
                    && error.message.contains(field)
                    && !error.message.contains(invalid)
            }) {
                failures.push(format!("{mutation}: {response:?}"));
            }
        }
    }
    let hook_calls = calls.load(Ordering::SeqCst);
    let audit_rows = pool
        .fetch_rows("SELECT event_id FROM HookAudit", &[])
        .await?;
    server.cleanup()?;
    assert!(
        failures.is_empty() && hook_calls == 0 && audit_rows.is_empty(),
        "{hook_calls} Before hook calls, {} committed audit rows\n{}",
        audit_rows.len(),
        failures.join("\n"),
    );
    Ok(())
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn principal_bound_upsert_matches_the_physical_temporal_key()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        "CREATE TABLE BoundRecords (id nvarchar(64) PRIMARY KEY, stamp datetime UNIQUE NOT NULL, label nvarchar(64) NOT NULL);
         INSERT INTO BoundRecords VALUES ('existing', CONVERT(datetime, '2026-04-09T00:00:00.003', 126), 'before');",
    ).await?;
    let pool = open_pool(&server).await?;
    let database = Database::<MssqlBackend>::builder(pool.clone())
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    let schema = schema_builder(database).finish();
    let response = schema
        .execute(
            async_graphql::Request::new(
                r#"
        mutation { upsertBoundRecord(input: {label: "after"}) { success } }
    "#,
            )
            .data(AuthSubject::new("2026-04-09T00:00:00.002")),
        )
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json()?["upsertBoundRecord"]["success"],
        true
    );
    let rows = pool
        .fetch_rows("SELECT id, label FROM BoundRecords", &[])
        .await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].try_get::<String, _>("id")?, "existing");
    assert_eq!(rows[0].try_get::<String, _>("label")?, "after");
    server.cleanup()?;
    Ok(())
}

mod mixed_scale_nested {
    use super::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        graphql_orm::async_graphql::SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TemporalParents",
        schema_policy = "external_writable"
    )]
    #[graphql(complex)]
    struct TemporalParent {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false, mssql_type = "DATETIME2(3)")]
        id: String,
        #[relation(
            target = "TemporalChild",
            from = "id",
            to = "parent_id",
            multiple,
            nested_create
        )]
        #[graphql(skip)]
        #[serde(default)]
        children: Vec<TemporalChild>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TemporalChildren",
        schema_policy = "external_writable",
        nested_create_keys = ["parent_id"]
    )]
    struct TemporalChild {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: String,
        #[graphql_orm(mssql_type = "DATETIME2(7)")]
        parent_id: String,
    }

    schema_roots! {
        backend: "mssql", schema_policy: "external_writable",
        query_custom_ops: [], entities: [TemporalParent, TemporalChild],
    }

    #[tokio::test]
    #[ignore = "starts disposable SQL Server"]
    async fn nested_child_with_higher_scale_uses_the_stored_parent_key()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut server = OwnedSqlServer::start().await?;
        execute_batch(
            &server.connection_string,
            "CREATE TABLE TemporalParents (id datetime2(3) NOT NULL PRIMARY KEY);
             CREATE TABLE TemporalChildren (
                 id nvarchar(64) NOT NULL PRIMARY KEY,
                 parent_id datetime2(7) NOT NULL
             );",
        )
        .await?;
        let pool = open_pool(&server).await?;
        let database = Database::<MssqlBackend>::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        let response = schema_builder(database)
            .finish()
            .execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createTemporalParent(input: {
                            id: "2026-04-09T00:00:00.1235", children: [{ id: "child" }]
                        }) {
                            success temporalParent { id }
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-nested-create")),
            )
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        assert_eq!(data["createTemporalParent"]["success"], true, "{data}");
        let rows = pool
            .fetch_rows(
                "SELECT parent.id FROM TemporalParents AS parent
                 JOIN TemporalChildren AS child ON child.parent_id = parent.id
                 WHERE child.id = 'child'",
                &[],
            )
            .await?;
        let children = pool
            .fetch_rows("SELECT parent_id FROM TemporalChildren", &[])
            .await?;
        assert_eq!(children.len(), 1);
        let child_key: String = children[0].try_get("parent_id")?;
        assert_eq!(child_key, "2026-04-09T00:00:00.124Z");
        assert_eq!(rows.len(), 1);
        server.cleanup()?;
        Ok(())
    }

    struct PolicyReadsParentTable(Arc<std::sync::Mutex<Vec<i32>>>);
    impl EntityPolicy<MssqlBackend> for PolicyReadsParentTable {
        fn can_access_entity<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            db: &'a Database<MssqlBackend>,
            entity_name: &'static str,
            _policy_key: Option<&'static str>,
            kind: EntityAccessKind,
            _surface: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity_name == "TemporalChild" && kind == EntityAccessKind::Write {
                    let rows = db
                        .pool()
                        .fetch_rows("SELECT COUNT(*) AS n FROM TemporalParents", &[])
                        .await
                        .map_err(|error| async_graphql::Error::new(error.to_string()))?;
                    let count: i32 = rows[0]
                        .try_get("n")
                        .map_err(|error| async_graphql::Error::new(error.to_string()))?;
                    self.0.lock().unwrap().push(count);
                }
                Ok(true)
            })
        }
    }

    struct TransformReadsParentTable(Arc<std::sync::Mutex<Vec<(i32, String)>>>);
    impl graphql_orm::graphql::orm::WriteInputTransform<MssqlBackend> for TransformReadsParentTable {
        fn before_create<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            db: &'a Database<MssqlBackend>,
            entity_name: &'static str,
            input: &'a mut (dyn std::any::Any + Send + Sync),
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if entity_name == "TemporalChild" {
                    let child = input
                        .downcast_ref::<CreateTemporalChildInput>()
                        .expect("child create input");
                    let parent_id = child.parent_id.clone();
                    let rows = db
                        .pool()
                        .fetch_rows("SELECT COUNT(*) AS n FROM TemporalParents", &[])
                        .await
                        .map_err(|error| async_graphql::Error::new(error.to_string()))?;
                    let count: i32 = rows[0]
                        .try_get("n")
                        .map_err(|error| async_graphql::Error::new(error.to_string()))?;
                    self.0.lock().unwrap().push((count, parent_id));
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    #[ignore = "starts disposable SQL Server"]
    async fn nested_child_policy_reading_parent_table_completes_before_transaction()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut server = OwnedSqlServer::start().await?;
        execute_batch(
            &server.connection_string,
            "CREATE TABLE TemporalParents (id datetime2(3) NOT NULL PRIMARY KEY);
             CREATE TABLE TemporalChildren (
                 id nvarchar(64) NOT NULL PRIMARY KEY,
                 parent_id datetime2(7) NOT NULL
             );
             INSERT INTO TemporalParents VALUES ('2000-01-01');",
        )
        .await?;

        // Default pool with short query timeout catches lock-wait against uncommitted parent insert.
        let pool = MssqlPool::connect_ado_external_writable_with(
            &server.connection_string,
            MssqlPoolOptions::new().query_timeout(Some(std::time::Duration::from_secs(3))),
        )
        .await?;
        let policy_counts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let transform_observations = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut database = Database::<MssqlBackend>::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        database.set_entity_policy(PolicyReadsParentTable(policy_counts.clone()));
        database
            .set_write_input_transform(TransformReadsParentTable(transform_observations.clone()));
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schema_builder(database).finish().execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createTemporalParent(input: {
                            id: "2026-04-09T00:00:00.1235", children: [{ id: "child-1" }]
                        }) {
                            success temporalParent { id }
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-nested-policy")),
            ),
        )
        .await
        .map_err(|_| "nested create timed out waiting on uncommitted parent row lock")?;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        assert_eq!(data["createTemporalParent"]["success"], true, "{data}");
        assert_eq!(*policy_counts.lock().unwrap(), vec![1]);
        assert_eq!(
            *transform_observations.lock().unwrap(),
            vec![(1, "2026-04-09T00:00:00.124Z".to_owned())]
        );

        // A one-connection pool must also complete without deadlocking on pool acquire.
        let single_pool = MssqlPool::connect_ado_external_writable_with(
            &server.connection_string,
            MssqlPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(std::time::Duration::from_secs(3))
                .query_timeout(Some(std::time::Duration::from_secs(3))),
        )
        .await?;
        let single_counts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut single_db = Database::<MssqlBackend>::builder(single_pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        single_db.set_entity_policy(PolicyReadsParentTable(single_counts.clone()));
        let single_response = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            schema_builder(single_db).finish().execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createTemporalParent(input: {
                            id: "2026-04-10T00:00:00.1235", children: [{ id: "child-2" }]
                        }) {
                            success
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-nested-single-conn")),
            ),
        )
        .await
        .map_err(|_| "nested create deadlocked on one-connection pool")?;
        assert!(
            single_response.errors.is_empty(),
            "{:?}",
            single_response.errors
        );
        assert_eq!(*single_counts.lock().unwrap(), vec![2]);

        let joined = pool
            .fetch_rows(
                "SELECT child.id, child.parent_id FROM TemporalParents AS parent
                 JOIN TemporalChildren AS child ON child.parent_id = parent.id
                 ORDER BY child.id",
                &[],
            )
            .await?;
        assert_eq!(joined.len(), 2);
        assert_eq!(
            joined[0].try_get::<String, _>("parent_id")?,
            "2026-04-09T00:00:00.124Z"
        );
        assert_eq!(
            joined[1].try_get::<String, _>("parent_id")?,
            "2026-04-10T00:00:00.124Z"
        );
        server.cleanup()?;
        Ok(())
    }
}

mod offset_and_time_nested {
    use super::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        graphql_orm::async_graphql::SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "OffsetParents",
        schema_policy = "external_writable"
    )]
    #[graphql(complex)]
    struct OffsetParent {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false, mssql_type = "DATETIMEOFFSET(3)")]
        id: String,
        #[relation(
            target = "OffsetChild",
            from = "id",
            to = "parent_id",
            multiple,
            nested_create
        )]
        #[graphql(skip)]
        #[serde(default)]
        children: Vec<OffsetChild>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "OffsetChildren",
        schema_policy = "external_writable",
        nested_create_keys = ["parent_id"]
    )]
    struct OffsetChild {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: String,
        #[graphql_orm(mssql_type = "DATETIMEOFFSET(7)")]
        parent_id: String,
    }

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        graphql_orm::async_graphql::SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TimeParents",
        schema_policy = "external_writable"
    )]
    #[graphql(complex)]
    struct TimeParent {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false, mssql_type = "TIME(3)")]
        id: String,
        #[relation(
            target = "DateTimeChild",
            from = "id",
            to = "parent_id",
            multiple,
            nested_create
        )]
        #[graphql(skip)]
        #[serde(default)]
        children: Vec<DateTimeChild>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "DateTimeChildren",
        schema_policy = "external_writable",
        nested_create_keys = ["parent_id"]
    )]
    struct DateTimeChild {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: String,
        #[graphql_orm(mssql_type = "DATETIME2(3)")]
        parent_id: String,
    }

    schema_roots! {
        backend: "mssql", schema_policy: "external_writable",
        query_custom_ops: [], entities: [OffsetParent, OffsetChild, TimeParent, DateTimeChild],
    }

    #[tokio::test]
    #[ignore = "starts disposable SQL Server"]
    async fn nested_temporal_preserves_offset_and_refuses_time_to_datetime()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut server = OwnedSqlServer::start().await?;
        execute_batch(
            &server.connection_string,
            "CREATE TABLE OffsetParents (id datetimeoffset(3) NOT NULL PRIMARY KEY);
             CREATE TABLE OffsetChildren (
                 id nvarchar(64) NOT NULL PRIMARY KEY,
                 parent_id datetimeoffset(7) NOT NULL
             );
             CREATE TABLE TimeParents (id time(3) NOT NULL PRIMARY KEY);
             CREATE TABLE DateTimeChildren (
                 id nvarchar(64) NOT NULL PRIMARY KEY,
                 parent_id datetime2(3) NOT NULL
             );",
        )
        .await?;
        let pool = open_pool(&server).await?;
        let database = Database::<MssqlBackend>::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        let schema = schema_builder(database).finish();

        let ok = schema
            .execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createOffsetParent(input: {
                            id: "2026-04-09T00:00:00.1235+02:00",
                            children: [{ id: "offset-child" }]
                        }) {
                            success offsetParent { id }
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-offset")),
            )
            .await;
        assert!(ok.errors.is_empty(), "{ok:?}");
        let joined = pool
            .fetch_rows(
                "SELECT child.parent_id, DATEPART(TZOFFSET, child.parent_id) AS tz
                 FROM OffsetParents AS parent
                 JOIN OffsetChildren AS child ON child.parent_id = parent.id
                 WHERE child.id = 'offset-child'",
                &[],
            )
            .await?;
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].try_get::<i32, _>("tz")?, 120);
        assert_eq!(
            joined[0].try_get::<String, _>("parent_id")?,
            "2026-04-09T00:00:00.124+02:00"
        );

        let refused = schema
            .execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createTimeParent(input: {
                            id: "12:34:56.123",
                            children: [{ id: "bad-child" }]
                        }) {
                            success
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-time")),
            )
            .await;
        let error = refused
            .errors
            .first()
            .unwrap_or_else(|| panic!("{refused:?}"));
        assert_eq!(
            error.extensions.as_ref().and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::from("INVALID_INPUT")),
            "{refused:?}"
        );
        for table in ["TimeParents", "DateTimeChildren"] {
            assert!(
                pool.fetch_rows(&format!("SELECT id FROM {table}"), &[])
                    .await?
                    .is_empty(),
                "expected {table} to stay empty"
            );
        }
        server.cleanup()?;
        Ok(())
    }
}

mod lower_scale_child {
    use super::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        graphql_orm::async_graphql::SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TemporalParents",
        schema_policy = "external_writable"
    )]
    #[graphql(complex)]
    struct TemporalParent {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false, mssql_type = "DATETIME2(7)")]
        id: String,
        #[relation(
            target = "TemporalChild",
            from = "id",
            to = "parent_id",
            multiple,
            nested_create
        )]
        #[graphql(skip)]
        #[serde(default)]
        children: Vec<TemporalChild>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "mssql",
        table = "TemporalChildren",
        schema_policy = "external_writable",
        nested_create_keys = ["parent_id"]
    )]
    struct TemporalChild {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: String,
        #[graphql_orm(mssql_type = "DATETIME2(3)")]
        parent_id: String,
    }

    schema_roots! {
        backend: "mssql", schema_policy: "external_writable",
        query_custom_ops: [], entities: [TemporalParent, TemporalChild],
    }

    #[tokio::test]
    #[ignore = "starts disposable SQL Server"]
    async fn nested_child_with_lower_scale_refuses_loss_and_rolls_back()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut server = OwnedSqlServer::start().await?;
        execute_batch(
            &server.connection_string,
            "CREATE TABLE TemporalParents (id datetime2(7) NOT NULL PRIMARY KEY);
             CREATE TABLE TemporalChildren (
                 id nvarchar(64) NOT NULL PRIMARY KEY,
                 parent_id datetime2(3) NOT NULL
             );",
        )
        .await?;
        let pool = open_pool(&server).await?;
        let database = Database::<MssqlBackend>::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        let schema = schema_builder(database).finish();
        let response = schema
            .execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                        createTemporalParent(input: {
                            id: "2026-04-09T00:00:00.1235", children: [{ id: "child" }]
                        }) {
                            success temporalParent { id }
                        }
                    }"#,
                )
                .data(AuthSubject::new("temporal-nested-create")),
            )
            .await;
        let error = response
            .errors
            .first()
            .unwrap_or_else(|| panic!("{response:?}"));
        assert_eq!(
            error.extensions.as_ref().and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::from("INVALID_INPUT")),
            "{response:?}"
        );
        for table in ["TemporalParents", "TemporalChildren"] {
            assert!(
                pool.fetch_rows(&format!("SELECT id FROM {table}"), &[])
                    .await?
                    .is_empty()
            );
        }
        let exact = schema
            .execute(
                graphql_orm::async_graphql::Request::new(
                    r#"mutation {
                    createTemporalParent(input: {
                        id: "2026-04-09T00:00:00.124", children: [{ id: "child" }]
                    }) { success }
                }"#,
                )
                .data(AuthSubject::new("temporal-nested-create")),
            )
            .await;
        assert!(exact.errors.is_empty(), "{exact:?}");
        assert_eq!(
            exact.data.into_json()?["createTemporalParent"]["success"],
            true
        );
        let joined = pool
            .fetch_rows(
                "SELECT parent.id FROM TemporalParents AS parent
             JOIN TemporalChildren AS child ON child.parent_id = parent.id",
                &[],
            )
            .await?;
        assert_eq!(joined.len(), 1);

        server.cleanup()?;
        Ok(())
    }
}

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "CompositeRecords",
    schema_policy = "external_writable",
    repository_mutations = true,
    upsert = "group_id,stamp"
)]
struct CompositeRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    group_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false, mssql_type = "DATETIME")]
    stamp: String,
    #[filterable]
    label: String,
}

struct AllowComposite;
impl EntityPolicy<MssqlBackend> for AllowComposite {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<MssqlBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Clone, Default)]
struct CompositeAfterIds(Arc<std::sync::Mutex<Vec<String>>>);
impl MutationHook<MssqlBackend> for CompositeAfterIds {
    fn on_mutation<'a>(
        &'a self,
        _request: Option<&'a async_graphql::Context<'_>>,
        _ctx: &'a mut MutationContext<'_, MssqlBackend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase == MutationPhase::After {
                self.0.lock().unwrap().push(event.id.clone());
            }
            Ok(())
        })
    }
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn composite_repository_after_hook_ids_use_the_stored_temporal_key()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        "CREATE TABLE CompositeRecords (
            group_id nvarchar(64) NOT NULL, stamp datetime NOT NULL,
            label nvarchar(64) NOT NULL, PRIMARY KEY (group_id, stamp)
        );",
    )
    .await?;
    let pool = open_pool(&server).await?;
    let mut database = Database::<MssqlBackend>::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    database.set_entity_policy(AllowComposite);
    let ids = CompositeAfterIds::default();
    database.set_mutation_hook(ids.clone());
    let supplied = CompositeRecordKey {
        group_id: "group".into(),
        stamp: "2026-04-09T00:00:00.002".into(),
    };
    let created = CompositeRecord::insert(
        &database,
        CreateCompositeRecordInput {
            group_id: supplied.group_id.clone(),
            stamp: supplied.stamp.clone(),
            label: "created".into(),
        },
    )
    .await?;
    assert_eq!(created.stamp, "2026-04-09T00:00:00.003Z");
    let stored = CompositeRecordKey {
        group_id: created.group_id,
        stamp: created.stamp,
    };
    for key in [&supplied, &stored] {
        let updated = CompositeRecord::update_by_key(
            &database,
            key,
            UpdateCompositeRecordInput {
                label: Some("updated".into()),
            },
        )
        .await?;
        assert!(updated.is_some());
    }
    let upserted = CompositeRecord::upsert(
        &database,
        CreateCompositeRecordInput {
            group_id: supplied.group_id.clone(),
            stamp: supplied.stamp.clone(),
            label: "upserted".into(),
        },
    )
    .await?;
    assert_eq!(upserted.entity.stamp, stored.stamp);
    assert!(CompositeRecord::delete_by_key(&database, &supplied).await?);
    let after = ids.0.lock().unwrap().clone();
    assert_eq!(after.len(), 5);
    assert!(after.iter().all(|id| id == &after[2]), "{after:?}");
    server.cleanup()?;
    Ok(())
}

#[derive(Clone, Default)]
struct CompositePhaseIds(Arc<std::sync::Mutex<Vec<(bool, ChangeAction, String)>>>);
impl MutationHook<MssqlBackend> for CompositePhaseIds {
    fn on_mutation<'a>(
        &'a self,
        _request: Option<&'a async_graphql::Context<'_>>,
        _ctx: &'a mut MutationContext<'_, MssqlBackend>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().push((
                event.phase == MutationPhase::Before,
                event.action,
                event.id.clone(),
            ));
            Ok(())
        })
    }
}

#[tokio::test]
#[ignore = "starts disposable SQL Server"]
async fn composite_repository_before_and_after_hook_ids_match_stored_temporal_key()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        "CREATE TABLE CompositeRecords (
            group_id nvarchar(64) NOT NULL, stamp datetime NOT NULL,
            label nvarchar(64) NOT NULL, PRIMARY KEY (group_id, stamp)
        );",
    )
    .await?;
    let pool = open_pool(&server).await?;
    let mut database = Database::<MssqlBackend>::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    database.set_entity_policy(AllowComposite);
    let events = CompositePhaseIds::default();
    database.set_mutation_hook(events.clone());

    let supplied = CompositeRecordKey {
        group_id: "group".into(),
        stamp: "2026-04-09T00:00:00.002".into(),
    };
    let created = CompositeRecord::insert(
        &database,
        CreateCompositeRecordInput {
            group_id: supplied.group_id.clone(),
            stamp: supplied.stamp.clone(),
            label: "created".into(),
        },
    )
    .await?;
    assert_eq!(created.stamp, "2026-04-09T00:00:00.003Z");

    let updated = CompositeRecord::update_by_key(
        &database,
        &supplied,
        UpdateCompositeRecordInput {
            label: Some("updated".into()),
        },
    )
    .await?;
    assert!(updated.is_some());

    let predicate = CompositeRecord::update_if(
        &database,
        &supplied,
        CompositeRecordWhereInput {
            label: Some(StringFilter {
                eq: Some("updated".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        UpdateCompositeRecordInput {
            label: Some("predicate".into()),
        },
    )
    .await?;
    assert!(matches!(predicate, PredicateUpdateOutcome::Updated(_)));

    // Upsert of the supplied (unrounded) key updates the existing row.
    let upserted = CompositeRecord::upsert(
        &database,
        CreateCompositeRecordInput {
            group_id: supplied.group_id.clone(),
            stamp: supplied.stamp.clone(),
            label: "upserted".into(),
        },
    )
    .await?;
    assert_eq!(upserted.entity.stamp, created.stamp);

    assert!(CompositeRecord::delete_by_key(&database, &supplied).await?);

    let recorded = events.0.lock().unwrap().clone();
    // Insert (Before, After), update_by_key (Before, After),
    // update_if (Before, After), upsert of an existing row (Before, After),
    // delete_by_key (Before, After).
    assert_eq!(recorded.len(), 10, "{recorded:?}");
    let stored_id = &recorded[1].2;
    assert!(!recorded[1].0, "expected After event at index 1");
    for (label, before, after) in [
        ("update_by_key", &recorded[2], &recorded[3]),
        ("update_if", &recorded[4], &recorded[5]),
        ("upsert", &recorded[6], &recorded[7]),
        ("delete_by_key", &recorded[8], &recorded[9]),
    ] {
        assert!(before.0, "{label} expected Before: {recorded:?}");
        assert!(!after.0, "{label} expected After: {recorded:?}");
        assert_eq!(
            &before.2, &after.2,
            "{label} Before/After IDs diverged: before={} after={}",
            before.2, after.2
        );
        assert_eq!(
            &before.2, stored_id,
            "{label} Before ID did not match stored key: before={} stored={stored_id}",
            before.2
        );
    }
    server.cleanup()?;
    Ok(())
}
