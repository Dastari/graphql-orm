//! Owned SQL Server `IDENTITY` primary-key generated create contracts (#1644).
//!
//! Verifies `#[graphql_orm(auto_generated = "mssql_identity")]` on real
//! disposable SQL Server containers:
//! - Omits the primary key from create inputs and `INSERT` bindings (no UUIDs,
//!   no schema management, no `IDENTITY_INSERT`).
//! - Returns the actual server-assigned key and post-image on the same
//!   connection inside the caller transaction (`i16`, `i32`, `i64`, server
//!   defaults, zero-input `DEFAULT VALUES`, append-only, and GraphQL creates).
//! - Handles concurrent inserts with distinct keys and zero cross-talk.
//! - Preserves rollback gaps and post-commit-only `Changed` event delivery.
//! - Uses `SCOPE_IDENTITY()` so `AFTER INSERT` triggers inserting into another
//!   `IDENTITY` table never pollute the returned key, and trigger-updated
//!   columns appear in the returned post-image.
//! - Fails closed when `SCOPE_IDENTITY()` is `NULL` (for example under an
//!   `INSTEAD OF INSERT` trigger) or overflows the Rust integer key type, and
//!   poisons the transaction against accidental commit.
//! - Preserves `EntityPolicy`, `RowPolicy`, and `MutationPhase::Before`/`After`
//!   hooks including hook rejection rollback.

use graphql_orm::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::owned_mssql::{OwnedSqlServer, execute_batch};

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityItems",
    plural = "IdentityItems",
    schema_policy = "external_writable"
)]
struct IdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "INT")]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    #[filterable(type = "string")]
    label: String,
    #[graphql_orm(write = false)]
    server_default: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityBigItems",
    plural = "IdentityBigItems",
    schema_policy = "external_writable"
)]
struct IdentityBigItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "BIGINT")]
    id: i64,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentitySmallItems",
    plural = "IdentitySmallItems",
    schema_policy = "external_writable"
)]
struct IdentitySmallItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "SMALLINT")]
    id: i16,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityOverflowItems",
    plural = "IdentityOverflowItems",
    schema_policy = "external_writable"
)]
struct IdentityOverflowItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i16,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityDefaultOnly",
    plural = "IdentityDefaultOnlyItems",
    schema_policy = "external_writable"
)]
struct IdentityDefaultOnly {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    #[graphql_orm(write = false)]
    issued_tag: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityAppendOnly",
    plural = "IdentityAppendOnlyItems",
    schema_policy = "external_writable",
    append_only = true
)]
struct IdentityAppendOnly {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    note: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityTriggered",
    plural = "IdentityTriggeredItems",
    schema_policy = "external_writable"
)]
struct IdentityTriggered {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
    #[graphql_orm(write = false)]
    tag: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityInsteadOf",
    plural = "IdentityInsteadOfItems",
    schema_policy = "external_writable"
)]
struct IdentityInsteadOf {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityGqlItems",
    plural = "IdentityGqlItems",
    schema_policy = "external_writable",
    auth = "none"
)]
struct IdentityGqlItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    #[filterable(type = "string")]
    #[sortable]
    label: String,
    #[graphql_orm(write = false)]
    origin: String,
}

schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [IdentityGqlItem],
    query_custom_ops: [],
    entities: [IdentityGqlItem],
}

type IdentitySchema = async_graphql::Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

#[derive(Clone)]
struct ConfigurableEntityPolicy {
    allow_writes: Arc<AtomicBool>,
}

impl Default for ConfigurableEntityPolicy {
    fn default() -> Self {
        Self {
            allow_writes: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl EntityPolicy<MssqlBackend> for ConfigurableEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<MssqlBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let allowed = match kind {
            EntityAccessKind::Read => true,
            EntityAccessKind::Write => self.allow_writes.load(Ordering::SeqCst),
        };
        Box::pin(async move { Ok(allowed) })
    }
}

#[derive(Clone, Default)]
struct LabelDenyingRowPolicy;

impl RowPolicy<MssqlBackend> for LabelDenyingRowPolicy {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<MssqlBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<MssqlBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if entity_name == "IdentityItem"
                && let Some(item) = row.downcast_ref::<IdentityItem>()
            {
                return Ok(!item.label.starts_with("deny-row-"));
            }
            Ok(true)
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RecordedHookEvent {
    phase: MutationPhase,
    entity_name: &'static str,
    id: String,
    change_fields: Vec<String>,
    has_after_state: bool,
}

#[derive(Clone, Default)]
struct RecordingIdentityHook {
    events: Arc<Mutex<Vec<RecordedHookEvent>>>,
    reject_before_label: Arc<Mutex<Option<String>>>,
    reject_after_label: Arc<Mutex<Option<String>>>,
}

impl MutationHook<MssqlBackend> for RecordingIdentityHook {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _hook_ctx: &'a mut MutationContext<'_, MssqlBackend>,
        event: &'a MutationEvent,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let events = self.events.clone();
        let reject_before = self.reject_before_label.clone();
        let reject_after = self.reject_after_label.clone();
        Box::pin(async move {
            let change_fields = event
                .changes
                .iter()
                .map(|change| change.field.clone())
                .collect::<Vec<_>>();
            let label_value = event.changes.iter().find_map(|change| {
                (change.field == "label").then(|| match &change.value {
                    SqlValue::String(value) => value.clone(),
                    other => format!("{other:?}"),
                })
            });
            events.lock().expect("hook lock").push(RecordedHookEvent {
                phase: event.phase.clone(),
                entity_name: event.entity_name,
                id: event.id.clone(),
                change_fields,
                has_after_state: event.after_state.is_some(),
            });
            if event.phase == MutationPhase::Before
                && let Some(ref forbidden) = *reject_before.lock().expect("reject_before lock")
                && label_value.as_deref() == Some(forbidden.as_str())
            {
                return Err(async_graphql::Error::new("rejected in Before hook"));
            }
            if event.phase == MutationPhase::After
                && let Some(ref forbidden) = *reject_after.lock().expect("reject_after lock")
                && label_value.as_deref() == Some(forbidden.as_str())
            {
                return Err(async_graphql::Error::new("rejected in After hook"));
            }
            Ok(())
        })
    }
}

fn writable_database(
    connection_string: &str,
    max_connections: usize,
    entity_policy: ConfigurableEntityPolicy,
) -> Result<Database<MssqlBackend>, Box<dyn std::error::Error>> {
    let config = graphql_orm::tiberius::Config::from_ado_string(connection_string)?;
    let pool = graphql_orm::db::mssql::MssqlPool::with_max_connections_external_writable(
        config,
        max_connections,
    );
    let mut database = Database::<MssqlBackend>::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    database.set_entity_policy(entity_policy);
    Ok(database)
}

#[test]
fn convert_mssql_identity_checks_exact_integer_bounds() {
    use graphql_orm::__private::repository_write::__convert_mssql_identity;

    assert_eq!(__convert_mssql_identity::<i16>(0).unwrap(), 0_i16);
    assert_eq!(__convert_mssql_identity::<i16>(-10).unwrap(), -10_i16);
    assert_eq!(
        __convert_mssql_identity::<i16>(i64::from(i16::MAX)).unwrap(),
        i16::MAX
    );
    assert!(__convert_mssql_identity::<i16>(i64::from(i16::MAX) + 1).is_err());
    assert!(__convert_mssql_identity::<i16>(i64::from(i16::MIN) - 1).is_err());

    assert_eq!(
        __convert_mssql_identity::<i32>(i64::from(i32::MAX)).unwrap(),
        i32::MAX
    );
    assert!(__convert_mssql_identity::<i32>(i64::from(i32::MAX) + 1).is_err());

    assert_eq!(__convert_mssql_identity::<i64>(i64::MAX).unwrap(), i64::MAX);
    assert_eq!(__convert_mssql_identity::<i64>(i64::MIN).unwrap(), i64::MIN);
}

const IDENTITY_SCHEMA_DDL: &str = r#"
CREATE TABLE dbo.GraphqlOrmIdentityItems (
    id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL,
    server_default NVARCHAR(64) NOT NULL DEFAULT (N'from-server-default')
);
CREATE TABLE dbo.GraphqlOrmIdentityBigItems (
    id BIGINT IDENTITY(10000000000,1) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL
);
CREATE TABLE dbo.GraphqlOrmIdentitySmallItems (
    id SMALLINT IDENTITY(10,2) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL
);
CREATE TABLE dbo.GraphqlOrmIdentityOverflowItems (
    id INT IDENTITY(40000,1) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL
);
CREATE TABLE dbo.GraphqlOrmIdentityDefaultOnly (
    id INT IDENTITY(100,1) NOT NULL PRIMARY KEY,
    issued_tag NVARCHAR(64) NOT NULL DEFAULT (N'default-ticket')
);
CREATE TABLE dbo.GraphqlOrmIdentityAppendOnly (
    id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
    note NVARCHAR(128) NOT NULL
);
CREATE TABLE dbo.GraphqlOrmIdentityAudit (
    audit_id BIGINT IDENTITY(1000,1) NOT NULL PRIMARY KEY,
    source_table NVARCHAR(64) NOT NULL,
    source_label NVARCHAR(128) NOT NULL
);
CREATE TABLE dbo.GraphqlOrmIdentityTriggered (
    id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL,
    tag NVARCHAR(64) NOT NULL DEFAULT (N'pending')
);
CREATE TABLE dbo.GraphqlOrmIdentityInsteadOf (
    id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL
);
CREATE TABLE dbo.GraphqlOrmIdentityGqlItems (
    id INT IDENTITY(50,1) NOT NULL PRIMARY KEY,
    label NVARCHAR(128) NOT NULL,
    origin NVARCHAR(64) NOT NULL DEFAULT (N'gql-default')
);
"#;

const AFTER_INSERT_TRIGGER: &str = r#"
CREATE TRIGGER dbo.TR_GraphqlOrmIdentityTriggered_AfterInsert
ON dbo.GraphqlOrmIdentityTriggered
AFTER INSERT
AS
BEGIN
    -- Deliberately leave NOCOUNT OFF and insert multiple rows into another
    -- IDENTITY(1000,1) table so @@IDENTITY diverges from SCOPE_IDENTITY().
    INSERT INTO dbo.GraphqlOrmIdentityAudit (source_table, source_label)
    SELECT N'triggered-1', label FROM inserted;
    INSERT INTO dbo.GraphqlOrmIdentityAudit (source_table, source_label)
    SELECT N'triggered-2', label FROM inserted;
    INSERT INTO dbo.GraphqlOrmIdentityAudit (source_table, source_label)
    SELECT N'triggered-3', label FROM inserted;
    UPDATE t
    SET t.tag = N'audited'
    FROM dbo.GraphqlOrmIdentityTriggered AS t
    INNER JOIN inserted AS i ON t.id = i.id;
END
"#;

const INSTEAD_OF_INSERT_TRIGGER: &str = r#"
CREATE TRIGGER dbo.TR_GraphqlOrmIdentityInsteadOf_Suppress
ON dbo.GraphqlOrmIdentityInsteadOf
INSTEAD OF INSERT
AS
BEGIN
    -- Divert to the audit table without inserting into the target table in the
    -- caller scope, so SCOPE_IDENTITY() in the caller batch is NULL.
    INSERT INTO dbo.GraphqlOrmIdentityAudit (source_table, source_label)
    SELECT N'instead-of-diverted', label FROM inserted;
END
"#;

async fn count_audit_rows(
    database: &Database<MssqlBackend>,
    source_table: &str,
) -> Result<i64, Box<dyn std::error::Error>> {
    let rows = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityAudit WHERE source_table = @P1",
            &[SqlValue::String(source_table.to_owned())],
        )
        .await?;
    Ok(rows[0].try_get::<i64, _>(0)?)
}

/// Exercises every SQL Server `IDENTITY` primary-key scenario against a real
/// test-owned disposable SQL Server 2022 container.
#[tokio::test]
#[ignore = "starts a test-owned SQL Server 2022 container"]
async fn mssql_identity_primary_key_creates_handle_triggers_concurrency_rollbacks_and_policies()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(&server.connection_string, IDENTITY_SCHEMA_DDL).await?;
    execute_batch(&server.connection_string, AFTER_INSERT_TRIGGER).await?;
    execute_batch(&server.connection_string, INSTEAD_OF_INSERT_TRIGGER).await?;

    let entity_policy = ConfigurableEntityPolicy::default();
    let hook = RecordingIdentityHook::default();
    let mut database = writable_database(&server.connection_string, 8, entity_policy.clone())?;
    database.set_row_policy(LabelDenyingRowPolicy);
    database.set_mutation_hook(hook.clone());

    let mut item_events = database
        .ensure_event_sender::<IdentityItemChangedEvent>()
        .subscribe();

    // -------------------------------------------------------------------------
    // 1. Basic repository creates: i32, i64 (> i32::MAX), i16, DEFAULT VALUES,
    //    append-only, insert_many, and GraphQL create mutation.
    // -------------------------------------------------------------------------
    let first = IdentityItem::insert(
        &database,
        CreateIdentityItemInput {
            label: "first".to_owned(),
        },
    )
    .await?;
    assert_eq!(first.id, 1);
    assert_eq!(first.label, "first");
    assert_eq!(first.server_default, "from-server-default");
    let first_event = item_events.recv().await?;
    assert_eq!(first_event.action, ChangeAction::Created);
    assert_eq!(first_event.id, 1);
    assert_eq!(first_event.entity.as_ref(), Some(&first));

    // Verify hooks saw empty id on Before, exact non-PK changes, and real key + after_state on After.
    {
        let recorded = hook.events.lock().expect("hook lock");
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].phase, MutationPhase::Before);
        assert_eq!(recorded[0].entity_name, "IdentityItem");
        assert_eq!(recorded[0].id, "");
        assert_eq!(recorded[0].change_fields, vec!["label".to_string()]);
        assert!(!recorded[0].has_after_state);
        assert_eq!(recorded[1].phase, MutationPhase::After);
        assert_eq!(recorded[1].entity_name, "IdentityItem");
        assert_eq!(recorded[1].id, "1");
        assert_eq!(recorded[1].change_fields, vec!["label".to_string()]);
        assert!(recorded[1].has_after_state);
    }

    // BIGINT IDENTITY exceeding i32::MAX
    let big = IdentityBigItem::insert(
        &database,
        CreateIdentityBigItemInput {
            label: "big-one".to_owned(),
        },
    )
    .await?;
    assert_eq!(big.id, 10_000_000_000);
    assert_eq!(
        IdentityBigItem::find_by_id(&database, &big.id).await?,
        Some(big.clone())
    );

    // SMALLINT IDENTITY with step 2
    let small_a = IdentitySmallItem::insert(
        &database,
        CreateIdentitySmallItemInput {
            label: "small-a".to_owned(),
        },
    )
    .await?;
    let small_b = IdentitySmallItem::insert(
        &database,
        CreateIdentitySmallItemInput {
            label: "small-b".to_owned(),
        },
    )
    .await?;
    assert_eq!(small_a.id, 10);
    assert_eq!(small_b.id, 12);

    // Zero non-PK insert columns (`INSERT INTO ... DEFAULT VALUES`)
    let default_only =
        IdentityDefaultOnly::insert(&database, CreateIdentityDefaultOnlyInput {}).await?;
    assert_eq!(default_only.id, 100);
    assert_eq!(default_only.issued_tag, "default-ticket");

    // Append-only repository entity
    let append_row = IdentityAppendOnly::insert(
        &database,
        CreateIdentityAppendOnlyInput {
            note: "immutable-entry".to_owned(),
        },
    )
    .await?;
    assert_eq!(append_row.id, 1);
    assert_eq!(append_row.note, "immutable-entry");

    // insert_many in one transaction
    let batch = IdentityItem::insert_many(
        &database,
        [
            CreateIdentityItemInput {
                label: "batch-1".to_owned(),
            },
            CreateIdentityItemInput {
                label: "batch-2".to_owned(),
            },
        ],
    )
    .await?;
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].id, 2);
    assert_eq!(batch[1].id, 3);
    assert_eq!(item_events.recv().await?.id, 2);
    assert_eq!(item_events.recv().await?.id, 3);

    // GraphQL generated create mutation with IDENTITY PK
    let gql_schema: IdentitySchema = schema_builder(database.clone()).finish();
    let gql_response = gql_schema
        .execute(
            r#"mutation {
                createIdentityGqlItem(input: { label: "from-graphql" }) {
                    success
                    error
                    identityGqlItem { id label origin }
                }
            }"#,
        )
        .await;
    assert!(gql_response.errors.is_empty(), "{:?}", gql_response.errors);
    let gql_json = gql_response.data.into_json()?;
    assert_eq!(
        gql_json["createIdentityGqlItem"]["success"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        gql_json["createIdentityGqlItem"]["identityGqlItem"]["id"],
        serde_json::json!(50)
    );
    assert_eq!(
        gql_json["createIdentityGqlItem"]["identityGqlItem"]["origin"],
        serde_json::json!("gql-default")
    );

    // -------------------------------------------------------------------------
    // 2. Rollback gaps & caller-transaction visibility & zero leaked events.
    // -------------------------------------------------------------------------
    let rolled_back_id = Arc::new(Mutex::new(None::<i32>));
    let rolled_back_id_capture = rolled_back_id.clone();
    let tx_rollback = database
        .transaction(TransactionMode::Default, move |tx| {
            let capture = rolled_back_id_capture.clone();
            Box::pin(async move {
                let inserted = tx
                    .insert::<IdentityItem>(CreateIdentityItemInput {
                        label: "will-rollback".to_owned(),
                    })
                    .await?;
                assert_eq!(inserted.id, 4);
                assert_eq!(inserted.server_default, "from-server-default");
                // Visible on the same connection inside the caller's transaction
                let visible = tx.find_by_id::<IdentityItem>(&inserted.id).await?;
                assert_eq!(visible, Some(inserted.clone()));
                *capture.lock().expect("capture lock") = Some(inserted.id);
                Err::<(), _>(graphql_orm::graphql::errors::OrmPublicError::new(
                    graphql_orm::graphql::errors::OrmErrorCode::Conflict,
                ))
            })
        })
        .await;
    assert!(tx_rollback.is_err());
    let gap_id = rolled_back_id
        .lock()
        .expect("capture lock")
        .expect("transaction observed generated key");
    assert_eq!(gap_id, 4);
    assert_eq!(IdentityItem::find_by_id(&database, &gap_id).await?, None);
    // No Changed event leaked on rollback.
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), item_events.recv())
            .await
            .is_err(),
        "rollback must not emit Changed event"
    );

    let after_gap = IdentityItem::insert(
        &database,
        CreateIdentityItemInput {
            label: "after-rollback-gap".to_owned(),
        },
    )
    .await?;
    assert_eq!(
        after_gap.id, 5,
        "next insert after rollback must advance past the rolled-back identity"
    );
    let after_gap_event = item_events.recv().await?;
    assert_eq!(after_gap_event.id, 5);

    // -------------------------------------------------------------------------
    // 3. Concurrent inserts: 12 concurrent tasks -> distinct keys, matching post-images.
    // -------------------------------------------------------------------------
    let mut handles = Vec::new();
    for index in 0..12 {
        let db = database.clone();
        handles.push(tokio::spawn(async move {
            let label = format!("concurrent-{index:02}");
            let created = IdentityItem::insert(
                &db,
                CreateIdentityItemInput {
                    label: label.clone(),
                },
            )
            .await
            .map_err(|error| format!("concurrent insert {index} failed: {error}"))?;
            Ok::<(String, IdentityItem), String>((label, created))
        }));
    }
    let mut seen_ids = BTreeSet::new();
    let mut id_to_label = BTreeMap::new();
    for handle in handles {
        let (expected_label, created) = handle.await??;
        assert_eq!(
            created.label, expected_label,
            "caller must receive its own post-image"
        );
        assert_eq!(created.server_default, "from-server-default");
        assert!(
            seen_ids.insert(created.id),
            "concurrent inserts produced duplicate identity {}",
            created.id
        );
        id_to_label.insert(created.id, expected_label);
    }
    assert_eq!(seen_ids.len(), 12);
    for (id, expected_label) in &id_to_label {
        let persisted = IdentityItem::find_by_id(&database, id)
            .await?
            .expect("concurrently inserted row must exist");
        assert_eq!(&persisted.label, expected_label);
        let _ = item_events.recv().await?;
    }

    // -------------------------------------------------------------------------
    // 4. AFTER INSERT trigger inserting into another IDENTITY(1000,1) table
    //    and mutating the inserted row's post-image.
    // -------------------------------------------------------------------------
    let trig_1 = IdentityTriggered::insert(
        &database,
        CreateIdentityTriggeredInput {
            label: "trig-one".to_owned(),
        },
    )
    .await?;
    assert_eq!(
        trig_1.id, 1,
        "SCOPE_IDENTITY() must return target table identity, never audit table 1000+"
    );
    assert_eq!(trig_1.label, "trig-one");
    assert_eq!(
        trig_1.tag, "audited",
        "post-image readback must reflect AFTER INSERT trigger update"
    );

    let trig_2 = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let row = tx
                    .insert::<IdentityTriggered>(CreateIdentityTriggeredInput {
                        label: "trig-two".to_owned(),
                    })
                    .await?;
                assert_eq!(row.id, 2);
                assert_eq!(row.tag, "audited");
                Ok::<IdentityTriggered, graphql_orm::graphql::errors::OrmPublicError>(row)
            })
        })
        .await?;
    assert_eq!(trig_2.id, 2);
    assert_eq!(trig_2.tag, "audited");
    assert_eq!(count_audit_rows(&database, "triggered-1").await?, 2);
    assert_eq!(count_audit_rows(&database, "triggered-2").await?, 2);
    assert_eq!(count_audit_rows(&database, "triggered-3").await?, 2);

    // -------------------------------------------------------------------------
    // 5. Unsupported INSTEAD OF INSERT trigger refusal (fail closed & rollback).
    // -------------------------------------------------------------------------
    let instead_of_err = IdentityInsteadOf::insert(
        &database,
        CreateIdentityInsteadOfInput {
            label: "diverted-standalone".to_owned(),
        },
    )
    .await
    .expect_err("INSTEAD OF INSERT returning NULL SCOPE_IDENTITY() must fail closed");
    assert!(
        instead_of_err.to_string().contains("SCOPE_IDENTITY()"),
        "unexpected error: {instead_of_err}"
    );
    assert_eq!(
        count_audit_rows(&database, "instead-of-diverted").await?,
        0,
        "standalone INSTEAD OF refusal must roll back diverted trigger writes"
    );

    // Even if a caller transaction catches the error and attempts to return Ok(()),
    // both MssqlTransaction poisoning and WriteTracker must refuse commit!
    let swallowed_tx = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let err = tx
                    .insert::<IdentityInsteadOf>(CreateIdentityInsteadOfInput {
                        label: "diverted-swallowed".to_owned(),
                    })
                    .await
                    .expect_err("INSTEAD OF INSERT must fail inside transaction");
                assert!(err.to_string().contains("SCOPE_IDENTITY()"), "{err}");
                Ok::<(), graphql_orm::graphql::errors::OrmPublicError>(())
            })
        })
        .await;
    assert!(
        swallowed_tx.is_err(),
        "transaction must refuse commit after failed IDENTITY insert"
    );
    assert_eq!(
        count_audit_rows(&database, "instead-of-diverted").await?,
        0,
        "refused transaction commit must roll back diverted trigger writes"
    );

    // -------------------------------------------------------------------------
    // 6. Integer overflow refusal (INT IDENTITY(40000,1) into i16 PK).
    // -------------------------------------------------------------------------
    let overflow_err = IdentityOverflowItem::insert(
        &database,
        CreateIdentityOverflowItemInput {
            label: "overflows-i16".to_owned(),
        },
    )
    .await
    .expect_err("IDENTITY value exceeding i16::MAX must fail closed");
    assert!(
        overflow_err.to_string().contains("does not fit"),
        "unexpected overflow error: {overflow_err}"
    );
    let overflow_count_rows = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityOverflowItems",
            &[],
        )
        .await?;
    assert_eq!(
        overflow_count_rows[0].try_get::<i64, _>(0)?,
        0,
        "overflow failure must roll back the inserted row"
    );

    // -------------------------------------------------------------------------
    // 7. Policy & Hook preservation (EntityPolicy, RowPolicy, Before/After reject).
    // -------------------------------------------------------------------------
    // 7a. EntityPolicy denial
    entity_policy.allow_writes.store(false, Ordering::SeqCst);
    let entity_denied = IdentityItem::insert(
        &database,
        CreateIdentityItemInput {
            label: "entity-denied".to_owned(),
        },
    )
    .await;
    entity_policy.allow_writes.store(true, Ordering::SeqCst);
    assert!(entity_denied.is_err());

    // 7b. RowPolicy post-image denial rolls back & skips After hook & emits no event
    hook.events.lock().expect("hook lock").clear();
    let row_denied = IdentityItem::insert(
        &database,
        CreateIdentityItemInput {
            label: "deny-row-secret".to_owned(),
        },
    )
    .await;
    assert!(row_denied.is_err());
    {
        let recorded = hook.events.lock().expect("hook lock");
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].phase, MutationPhase::Before);
    }
    assert!(
        IdentityItem::query(&database)
            .filter(IdentityItemWhereInput {
                label: Some(StringFilter {
                    eq: Some("deny-row-secret".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all()
            .await?
            .is_empty()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), item_events.recv())
            .await
            .is_err()
    );

    // 7c. Before hook rejection aborts before INSERT
    hook.events.lock().expect("hook lock").clear();
    *hook.reject_before_label.lock().expect("reject lock") = Some("reject-before".to_owned());
    let before_rejected = IdentityItem::insert(
        &database,
        CreateIdentityItemInput {
            label: "reject-before".to_owned(),
        },
    )
    .await;
    *hook.reject_before_label.lock().expect("reject lock") = None;
    assert!(before_rejected.is_err());
    assert_eq!(hook.events.lock().expect("hook lock").len(), 1);

    // 7d. After hook rejection sees real key & post-image, then rolls back cleanly
    hook.events.lock().expect("hook lock").clear();
    *hook.reject_after_label.lock().expect("reject lock") = Some("reject-after".to_owned());
    let after_rejected = IdentityItem::insert(
        &database,
        CreateIdentityItemInput {
            label: "reject-after".to_owned(),
        },
    )
    .await;
    *hook.reject_after_label.lock().expect("reject lock") = None;
    assert!(after_rejected.is_err());
    {
        let recorded = hook.events.lock().expect("hook lock");
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].phase, MutationPhase::Before);
        assert_eq!(recorded[0].id, "");
        assert_eq!(recorded[1].phase, MutationPhase::After);
        assert!(
            recorded[1].id.parse::<i32>().is_ok(),
            "After hook must see real generated integer key, got {:?}",
            recorded[1].id
        );
        assert!(recorded[1].has_after_state);
    }
    assert!(
        IdentityItem::query(&database)
            .filter(IdentityItemWhereInput {
                label: Some(StringFilter {
                    eq: Some("reject-after".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all()
            .await?
            .is_empty(),
        "After hook rejection must roll back the inserted row"
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), item_events.recv())
            .await
            .is_err(),
        "After hook rejection must not emit Changed event"
    );

    server.cleanup()?;
    Ok(())
}
