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

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityMisconfigured",
    plural = "IdentityMisconfiguredItems",
    schema_policy = "external_writable"
)]
struct IdentityMisconfigured {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "GraphqlOrmIdentityItems",
    plural = "IdentityUnqualifiedItems",
    schema_policy = "external_writable"
)]
struct IdentityUnqualifiedItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
    #[graphql_orm(write = false)]
    server_default: String,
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
    #[graphql_orm(write_policy = "identity_label")]
    label: String,
    #[graphql_orm(write = false)]
    origin: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityAckItems",
    plural = "IdentityAckItems",
    schema_policy = "external_writable",
    create_acknowledge = true,
    auth = "none"
)]
struct IdentityAckItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    #[filterable(type = "string")]
    #[sortable]
    code: String,
    #[filterable(type = "string")]
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityTriggerResultSets",
    plural = "IdentityTriggerResultSets",
    schema_policy = "external_writable"
)]
struct IdentityTriggerResultSets {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityTriggerThrow",
    plural = "IdentityTriggerThrowItems",
    schema_policy = "external_writable"
)]
struct IdentityTriggerThrow {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityUniqueItems",
    plural = "IdentityUniqueItems",
    schema_policy = "external_writable"
)]
struct IdentityUniqueItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    #[unique]
    code: String,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityNegSmallItems",
    plural = "IdentityNegSmallItems",
    schema_policy = "external_writable"
)]
struct IdentityNegSmallItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "SMALLINT")]
    id: i16,
    label: String,
}

#[derive(RepositoryEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    table = "dbo.GraphqlOrmIdentityIntMaxItems",
    plural = "IdentityIntMaxItems",
    schema_policy = "external_writable"
)]
struct IdentityIntMaxItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity", mssql_type = "INT")]
    id: i32,
    label: String,
}

schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [IdentityGqlItem, IdentityAckItem],
    query_custom_ops: [],
    entities: [IdentityGqlItem, IdentityAckItem],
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
            if entity_name == "IdentityGqlItem"
                && let Some(item) = row.downcast_ref::<IdentityGqlItem>()
            {
                return Ok(!item.label.starts_with("deny-row-"));
            }
            Ok(true)
        })
    }
}

#[derive(Clone, Default)]
struct ConfigurableFieldPolicy {
    deny_label_write: Arc<AtomicBool>,
}

impl FieldPolicy<MssqlBackend> for ConfigurableFieldPolicy {
    fn can_read_field<'a>(
        &'a self,
        _ctx: &'a async_graphql::Context<'_>,
        _db: &'a Database<MssqlBackend>,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        _ctx: &'a async_graphql::Context<'_>,
        _db: &'a Database<MssqlBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let deny = entity_name == "IdentityGqlItem"
            && field_name == "label"
            && self.deny_label_write.load(Ordering::SeqCst);
        Box::pin(async move { Ok(!deny) })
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
    let field_policy = ConfigurableFieldPolicy::default();
    let hook = RecordingIdentityHook::default();
    let mut database = writable_database(&server.connection_string, 8, entity_policy.clone())?;
    database.set_row_policy(LabelDenyingRowPolicy);
    database.set_field_policy(field_policy.clone());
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
    // Verify `id` is absent from CreateIdentityGqlItemInput SDL.
    let sdl = gql_schema.sdl();
    let create_input_block = sdl
        .split("input CreateIdentityGqlItemInput {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("CreateIdentityGqlItemInput in SDL");
    assert!(
        !create_input_block.contains("id:"),
        "CreateIdentityGqlItemInput must omit IDENTITY pk `id`: {create_input_block}"
    );
    assert!(
        create_input_block.contains("label:"),
        "CreateIdentityGqlItemInput must contain writable field `label`: {create_input_block}"
    );

    hook.events.lock().expect("hook lock").clear();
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
    {
        let recorded = hook.events.lock().expect("hook lock");
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].phase, MutationPhase::Before);
        assert_eq!(recorded[0].entity_name, "IdentityGqlItem");
        assert_eq!(recorded[0].id, "");
        assert_eq!(recorded[1].phase, MutationPhase::After);
        assert_eq!(recorded[1].entity_name, "IdentityGqlItem");
        assert_eq!(recorded[1].id, "50");
        assert!(recorded[1].has_after_state);
    }

    // GraphQL RowPolicy::can_write_row denial rolls back cleanly and leaks no key.
    let gql_row_denied = gql_schema
        .execute(
            r#"mutation {
                createIdentityGqlItem(input: { label: "deny-row-gql" }) {
                    success
                    error
                    identityGqlItem { id label origin }
                }
            }"#,
        )
        .await;
    let gql_row_denied_has_forbidden = gql_row_denied.errors.iter().any(|err| {
        err.extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .is_some_and(|code| code == &async_graphql::Value::String("FORBIDDEN".to_owned()))
    }) || gql_row_denied
        .data
        .clone()
        .into_json()
        .ok()
        .is_some_and(|json| {
            json["createIdentityGqlItem"]["success"] == serde_json::Value::Bool(false)
                && json["createIdentityGqlItem"]["identityGqlItem"].is_null()
        });
    assert!(
        gql_row_denied_has_forbidden,
        "GraphQL RowPolicy denial must refuse create without returning row: errors={:?}, data={:?}",
        gql_row_denied.errors, gql_row_denied.data
    );
    let gql_row_denied_count = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityGqlItems WHERE label = N'deny-row-gql'",
            &[],
        )
        .await?;
    assert_eq!(gql_row_denied_count[0].try_get::<i64, _>(0)?, 0);

    // GraphQL FieldPolicy::can_write_field denial refuses before INSERT and persists nothing.
    field_policy.deny_label_write.store(true, Ordering::SeqCst);
    let gql_field_denied = gql_schema
        .execute(
            r#"mutation {
                createIdentityGqlItem(input: { label: "deny-field-gql" }) {
                    success
                    error
                    identityGqlItem { id label origin }
                }
            }"#,
        )
        .await;
    field_policy.deny_label_write.store(false, Ordering::SeqCst);
    let gql_field_denied_rejected = !gql_field_denied.errors.is_empty()
        || gql_field_denied
            .data
            .clone()
            .into_json()
            .ok()
            .is_some_and(|json| {
                json["createIdentityGqlItem"]["success"] == serde_json::Value::Bool(false)
                    && json["createIdentityGqlItem"]["identityGqlItem"].is_null()
            });
    assert!(
        gql_field_denied_rejected,
        "GraphQL FieldPolicy write denial must refuse create: errors={:?}, data={:?}",
        gql_field_denied.errors, gql_field_denied.data
    );
    let gql_field_denied_count = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityGqlItems WHERE label = N'deny-field-gql'",
            &[],
        )
        .await?;
    assert_eq!(gql_field_denied_count[0].try_get::<i64, _>(0)?, 0);

    // Update and delete by server-assigned IDENTITY primary key.
    let updated_first = IdentityItem::update_by_id(
        &database,
        &first.id,
        UpdateIdentityItemInput {
            label: Some("first-updated".to_owned()),
        },
    )
    .await?
    .expect("updated identity row must exist");
    assert_eq!(updated_first.id, first.id);
    assert_eq!(updated_first.label, "first-updated");
    assert_eq!(item_events.recv().await?.action, ChangeAction::Updated);

    let deleted = IdentityItem::delete_by_id(&database, &batch[1].id).await?;
    assert!(deleted, "delete_by_id must delete existing identity row");
    assert_eq!(
        IdentityItem::find_by_id(&database, &batch[1].id).await?,
        None
    );
    assert_eq!(item_events.recv().await?.action, ChangeAction::Deleted);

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

fn connection_for_login(base: &str, login: &str, password: &str) -> String {
    base.split(';')
        .map(|part| {
            if part.starts_with("user id=") {
                format!("user id={login}")
            } else if part.starts_with("password=") {
                format!("password={password}")
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Regression test for M1: refuses creates when the declared
/// `auto_generated = "mssql_identity"` primary key is NOT actually the table's
/// `IDENTITY` column (even when another column on the table IS `IDENTITY`), and
/// verifies that the `COLUMNPROPERTY(OBJECT_ID(...), ..., 'IsIdentity')` guard
/// succeeds under a least-privilege login holding only `SELECT`/`INSERT` grants.
#[tokio::test]
#[ignore = "starts a test-owned SQL Server 2022 container"]
async fn mssql_identity_refuses_non_identity_pk_and_supports_least_privilege_login()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        r#"
        CREATE TABLE dbo.GraphqlOrmIdentityItems (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL,
            server_default NVARCHAR(64) NOT NULL DEFAULT (N'from-server-default')
        );
        CREATE SEQUENCE dbo.GraphqlOrmIdentityMisconfiguredSeq AS INT START WITH 900 INCREMENT BY 1;
        CREATE TABLE dbo.GraphqlOrmIdentityMisconfigured (
            id INT NOT NULL PRIMARY KEY DEFAULT (NEXT VALUE FOR dbo.GraphqlOrmIdentityMisconfiguredSeq),
            rowno INT IDENTITY(1,1) NOT NULL,
            label NVARCHAR(128) NOT NULL
        );
        INSERT INTO dbo.GraphqlOrmIdentityMisconfigured (id, label)
        VALUES
            (11, N'victim-11'),
            (12, N'victim-12'),
            (13, N'victim-13'),
            (14, N'victim-14'),
            (15, N'victim-15'),
            (16, N'victim-16'),
            (17, N'victim-17'),
            (18, N'victim-18'),
            (19, N'victim-19'),
            (20, N'victim-20');
        CREATE LOGIN [identity_least_priv] WITH PASSWORD = 'Owned-identity-test-94!', CHECK_POLICY = OFF;
        CREATE USER [identity_least_priv] FOR LOGIN [identity_least_priv] WITH DEFAULT_SCHEMA = [dbo];
        GRANT SELECT ON dbo.__graphql_orm_restore_marker TO [identity_least_priv];
        GRANT SELECT, INSERT ON dbo.GraphqlOrmIdentityItems TO [identity_least_priv];
        GRANT SELECT, INSERT ON dbo.GraphqlOrmIdentityMisconfigured TO [identity_least_priv];
        CREATE LOGIN [identity_no_priv] WITH PASSWORD = 'Owned-identity-test-94!', CHECK_POLICY = OFF;
        CREATE USER [identity_no_priv] FOR LOGIN [identity_no_priv] WITH DEFAULT_SCHEMA = [dbo];
        GRANT SELECT ON dbo.__graphql_orm_restore_marker TO [identity_no_priv];
        "#,
    )
    .await?;

    let owner_db = writable_database(
        &server.connection_string,
        4,
        ConfigurableEntityPolicy::default(),
    )?;

    // 1. Standalone insert into a table whose PK is DEFAULT NEXT VALUE FOR seq
    //    while a DIFFERENT column (`rowno`) is IDENTITY must fail closed BEFORE
    //    INSERT: never return victim-11, never commit attacker row id=900, and
    //    never advance the sequence.
    let err = IdentityMisconfigured::insert(
        &owner_db,
        CreateIdentityMisconfiguredInput {
            label: "attacker".to_owned(),
        },
    )
    .await
    .expect_err("declared mssql_identity on non-IDENTITY PK must fail closed");
    assert!(
        err.to_string().contains("not an IDENTITY column"),
        "unexpected error: {err}"
    );
    let rows = owner_db
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityMisconfigured",
            &[],
        )
        .await?;
    assert_eq!(
        rows[0].try_get::<i64, _>(0)?,
        10,
        "misconfigured create must not insert any row"
    );
    let attacker_rows = owner_db
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityMisconfigured WHERE id = 900 OR label = N'attacker'",
            &[],
        )
        .await?;
    assert_eq!(
        attacker_rows[0].try_get::<i64, _>(0)?,
        0,
        "attacker row must never be persisted"
    );
    let seq_rows = owner_db
        .pool()
        .fetch_rows(
            "SELECT CAST(last_used_value AS INT) FROM sys.sequences WHERE name = N'GraphqlOrmIdentityMisconfiguredSeq'",
            &[],
        )
        .await?;
    assert_eq!(
        seq_rows[0].try_get::<Option<i32>, _>(0)?,
        None,
        "pre-INSERT guard must abort before advancing the sequence"
    );

    // 2. Swallowed inside a caller transaction after an earlier valid insert:
    //    commit must be refused and the earlier valid insert rolled back.
    let swallowed = owner_db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let valid = tx
                    .insert::<IdentityItem>(CreateIdentityItemInput {
                        label: "should-rollback-with-misconfigured".to_owned(),
                    })
                    .await?;
                assert_eq!(valid.id, 1);
                let _ = tx
                    .insert::<IdentityMisconfigured>(CreateIdentityMisconfiguredInput {
                        label: "attacker-in-tx".to_owned(),
                    })
                    .await
                    .expect_err("misconfigured insert must fail inside transaction");
                Ok::<(), graphql_orm::graphql::errors::OrmPublicError>(())
            })
        })
        .await;
    assert!(
        swallowed.is_err(),
        "transaction must refuse commit after non-IDENTITY PK guard failure"
    );
    let item_count = owner_db
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityItems",
            &[],
        )
        .await?;
    assert_eq!(
        item_count[0].try_get::<i64, _>(0)?,
        0,
        "earlier insert in poisoned transaction must roll back"
    );

    // 3. Least-privilege runtime login with ONLY SELECT/INSERT on the tables:
    //    succeeds on valid schema-qualified and unqualified IDENTITY tables,
    //    and still refuses the misconfigured table.
    let least_priv_conn = connection_for_login(
        &server.connection_string,
        "identity_least_priv",
        "Owned-identity-test-94!",
    );
    let least_priv_db =
        writable_database(&least_priv_conn, 4, ConfigurableEntityPolicy::default())?;

    let lp_qualified = IdentityItem::insert(
        &least_priv_db,
        CreateIdentityItemInput {
            label: "least-priv-qualified".to_owned(),
        },
    )
    .await?;
    assert_eq!(lp_qualified.label, "least-priv-qualified");
    assert_eq!(lp_qualified.server_default, "from-server-default");

    let lp_unqualified = IdentityUnqualifiedItem::insert(
        &least_priv_db,
        CreateIdentityUnqualifiedItemInput {
            label: "least-priv-unqualified".to_owned(),
        },
    )
    .await?;
    assert_eq!(lp_unqualified.id, lp_qualified.id + 1);
    assert_eq!(lp_unqualified.label, "least-priv-unqualified");

    let lp_misconfigured = IdentityMisconfigured::insert(
        &least_priv_db,
        CreateIdentityMisconfiguredInput {
            label: "least-priv-attacker".to_owned(),
        },
    )
    .await
    .expect_err("least-privilege login must also refuse non-IDENTITY PK");
    assert!(
        lp_misconfigured
            .to_string()
            .contains("not an IDENTITY column"),
        "unexpected least-privilege error: {lp_misconfigured}"
    );

    // 4. Login with NO grants on the table fails closed cleanly without inserting.
    let no_priv_conn = connection_for_login(
        &server.connection_string,
        "identity_no_priv",
        "Owned-identity-test-94!",
    );
    let no_priv_db = writable_database(&no_priv_conn, 4, ConfigurableEntityPolicy::default())?;
    let no_priv_err = IdentityItem::insert(
        &no_priv_db,
        CreateIdentityItemInput {
            label: "no-priv-attempt".to_owned(),
        },
    )
    .await
    .expect_err("login without table grants must fail closed");
    assert!(!no_priv_err.to_string().is_empty());

    server.cleanup()?;
    Ok(())
}

#[derive(Clone, Default)]
struct IdentityAckReplayHook {
    seen_codes: Arc<Mutex<BTreeMap<String, i32>>>,
    before_ids: Arc<Mutex<Vec<String>>>,
    after_ids: Arc<Mutex<Vec<String>>>,
}

impl MutationHook<MssqlBackend> for IdentityAckReplayHook {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_, MssqlBackend>,
        event: &'a MutationEvent,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let seen_codes = self.seen_codes.clone();
        let before_ids = self.before_ids.clone();
        let after_ids = self.after_ids.clone();
        Box::pin(async move {
            if event.entity_name != "IdentityAckItem" {
                return Ok(());
            }
            let code = event.changes.iter().find_map(|change| {
                (change.field == "code").then(|| match &change.value {
                    SqlValue::String(value) => value.clone(),
                    other => format!("{other:?}"),
                })
            });
            match event.phase {
                MutationPhase::Before => {
                    before_ids
                        .lock()
                        .expect("before lock")
                        .push(event.id.clone());
                    if let Some(code) = code
                        && let Some(&existing_id) =
                            seen_codes.lock().expect("codes lock").get(&code)
                        && hook_ctx.can_acknowledge_create_without_write::<IdentityAckItem>()
                    {
                        hook_ctx
                            .acknowledge_create_without_write::<IdentityAckItem>(existing_id)?;
                    }
                }
                MutationPhase::After => {
                    after_ids.lock().expect("after lock").push(event.id.clone());
                    if let Some(row) = event.after::<IdentityAckItem>()? {
                        seen_codes
                            .lock()
                            .expect("codes lock")
                            .insert(row.code.clone(), row.id);
                    }
                }
            }
            Ok(())
        })
    }
}

/// Covers L1 edge cases and L2 (`create_acknowledge = true`) on a real
/// test-owned disposable SQL Server 2022 container:
/// - `AFTER INSERT` trigger emitting decoy `[__gom_identity]`, multi-row,
///   empty, and `NULL` result sets before the trailing identity `SELECT`.
/// - Trigger `THROW`, unique-key violation (2627), and `i16` overflow caught
///   inside caller transactions poisoning commit and rolling back earlier writes.
/// - Negative `SMALLINT` seed (`-32768`) and `INT` identity exhaustion (8115).
/// - `create_acknowledge = true` replay on an `mssql_identity` GraphQL entity.
#[tokio::test]
#[ignore = "starts a test-owned SQL Server 2022 container"]
async fn mssql_identity_triggers_edge_cases_and_create_acknowledge()
-> Result<(), Box<dyn std::error::Error>> {
    let mut server = OwnedSqlServer::start().await?;
    execute_batch(
        &server.connection_string,
        r#"
        CREATE TABLE dbo.GraphqlOrmIdentityItems (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL,
            server_default NVARCHAR(64) NOT NULL DEFAULT (N'from-server-default')
        );
        CREATE TABLE dbo.GraphqlOrmIdentityTriggerResultSets (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.GraphqlOrmIdentityTriggerThrow (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.GraphqlOrmIdentityUniqueItems (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            code NVARCHAR(64) NOT NULL UNIQUE,
            label NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.GraphqlOrmIdentityOverflowItems (
            id INT IDENTITY(40000,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.GraphqlOrmIdentityNegSmallItems (
            id SMALLINT IDENTITY(-32768,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.GraphqlOrmIdentityIntMaxItems (
            id INT IDENTITY(2147483647,1) NOT NULL PRIMARY KEY,
            label NVARCHAR(128) NOT NULL
        );
        CREATE TABLE dbo.GraphqlOrmIdentityAckItems (
            id INT IDENTITY(1,1) NOT NULL PRIMARY KEY,
            code NVARCHAR(64) NOT NULL UNIQUE,
            label NVARCHAR(128) NOT NULL
        );
        "#,
    )
    .await?;

    execute_batch(
        &server.connection_string,
        r#"
        CREATE TRIGGER dbo.TR_GraphqlOrmIdentityTriggerResultSets_Decoys
        ON dbo.GraphqlOrmIdentityTriggerResultSets
        AFTER INSERT
        AS
        BEGIN
            -- Decoy 1-row [__gom_identity] result set
            SELECT CAST(424242 AS BIGINT) AS [__gom_identity];
            -- Multi-row, multi-column result set
            SELECT 1 AS decoy_a, 2 AS decoy_b
            UNION ALL
            SELECT 3, 4;
            -- Empty result set
            SELECT CAST(999 AS BIGINT) AS [__gom_identity] WHERE 1 = 0;
            -- NULL [__gom_identity] result set
            SELECT CAST(NULL AS BIGINT) AS [__gom_identity];
        END
        "#,
    )
    .await?;

    execute_batch(
        &server.connection_string,
        r#"
        CREATE TRIGGER dbo.TR_GraphqlOrmIdentityTriggerThrow_Fail
        ON dbo.GraphqlOrmIdentityTriggerThrow
        AFTER INSERT
        AS
        BEGIN
            THROW 51001, N'simulated trigger failure', 1;
        END
        "#,
    )
    .await?;

    let ack_hook = IdentityAckReplayHook::default();
    let mut database = writable_database(
        &server.connection_string,
        4,
        ConfigurableEntityPolicy::default(),
    )?;
    database.set_mutation_hook(ack_hook.clone());

    // 1. AFTER INSERT trigger emitting decoy [__gom_identity], multi-row, empty,
    //    and NULL result sets: trailing real SCOPE_IDENTITY() set wins.
    let rs_1 = IdentityTriggerResultSets::insert(
        &database,
        CreateIdentityTriggerResultSetsInput {
            label: "rs-1".to_owned(),
        },
    )
    .await?;
    let rs_2 = IdentityTriggerResultSets::insert(
        &database,
        CreateIdentityTriggerResultSetsInput {
            label: "rs-2".to_owned(),
        },
    )
    .await?;
    assert_eq!(rs_1.id, 1);
    assert_eq!(rs_2.id, 2);

    // 2. Trigger THROW standalone fails closed; caught inside a caller transaction
    //    refuses commit and rolls back an earlier valid insert.
    let trig_throw_standalone = IdentityTriggerThrow::insert(
        &database,
        CreateIdentityTriggerThrowInput {
            label: "standalone-throw".to_owned(),
        },
    )
    .await;
    assert!(trig_throw_standalone.is_err());

    let trig_throw_swallowed = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let earlier = tx
                    .insert::<IdentityItem>(CreateIdentityItemInput {
                        label: "rollback-trigger-throw".to_owned(),
                    })
                    .await?;
                assert_eq!(earlier.id, 1);
                let _ = tx
                    .insert::<IdentityTriggerThrow>(CreateIdentityTriggerThrowInput {
                        label: "tx-throw".to_owned(),
                    })
                    .await
                    .expect_err("trigger THROW must fail inside transaction");
                Ok::<(), graphql_orm::graphql::errors::OrmPublicError>(())
            })
        })
        .await;
    assert!(
        trig_throw_swallowed.is_err(),
        "swallowed trigger THROW must refuse transaction commit"
    );

    // 3. Unique-constraint violation (error 2627) caught inside a caller transaction
    //    refuses commit and rolls back an earlier valid insert.
    let uniq_1 = IdentityUniqueItem::insert(
        &database,
        CreateIdentityUniqueItemInput {
            code: "dup-code".to_owned(),
            label: "original".to_owned(),
        },
    )
    .await?;
    assert_eq!(uniq_1.id, 1);

    let unique_swallowed = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let _earlier = tx
                    .insert::<IdentityItem>(CreateIdentityItemInput {
                        label: "rollback-unique-violation".to_owned(),
                    })
                    .await?;
                let _ = tx
                    .insert::<IdentityUniqueItem>(CreateIdentityUniqueItemInput {
                        code: "dup-code".to_owned(),
                        label: "duplicate".to_owned(),
                    })
                    .await
                    .expect_err("duplicate unique code must fail inside transaction");
                Ok::<(), graphql_orm::graphql::errors::OrmPublicError>(())
            })
        })
        .await;
    assert!(
        unique_swallowed.is_err(),
        "swallowed unique-key violation must refuse transaction commit"
    );

    // 4. i16 overflow caught inside a caller transaction refuses commit through
    //    WriteTracker and rolls back both earlier and overflowed inserts.
    let overflow_swallowed = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let _earlier = tx
                    .insert::<IdentityItem>(CreateIdentityItemInput {
                        label: "rollback-i16-overflow".to_owned(),
                    })
                    .await?;
                let err = tx
                    .insert::<IdentityOverflowItem>(CreateIdentityOverflowItemInput {
                        label: "overflows-in-tx".to_owned(),
                    })
                    .await
                    .expect_err("i16 overflow must fail inside transaction");
                assert!(err.to_string().contains("does not fit"), "{err}");
                Ok::<(), graphql_orm::graphql::errors::OrmPublicError>(())
            })
        })
        .await;
    assert!(
        overflow_swallowed.is_err(),
        "swallowed i16 overflow must refuse transaction commit"
    );
    let overflow_rows = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityOverflowItems",
            &[],
        )
        .await?;
    assert_eq!(overflow_rows[0].try_get::<i64, _>(0)?, 0);

    // 5. Negative SMALLINT seed (-32768, 1) returns -32768 then -32767.
    let neg_1 = IdentityNegSmallItem::insert(
        &database,
        CreateIdentityNegSmallItemInput {
            label: "neg-min".to_owned(),
        },
    )
    .await?;
    let neg_2 = IdentityNegSmallItem::insert(
        &database,
        CreateIdentityNegSmallItemInput {
            label: "neg-next".to_owned(),
        },
    )
    .await?;
    assert_eq!(neg_1.id, i16::MIN);
    assert_eq!(neg_2.id, i16::MIN + 1);

    // 6. INT identity exhaustion (SQL Server arithmetic overflow error 8115):
    //    first insert succeeds with i32::MAX, second fails closed and poisons tx.
    let max_1 = IdentityIntMaxItem::insert(
        &database,
        CreateIdentityIntMaxItemInput {
            label: "at-int-max".to_owned(),
        },
    )
    .await?;
    assert_eq!(max_1.id, i32::MAX);

    let max_2_err = IdentityIntMaxItem::insert(
        &database,
        CreateIdentityIntMaxItemInput {
            label: "past-int-max".to_owned(),
        },
    )
    .await
    .expect_err("INT IDENTITY overflow past i32::MAX must fail with error 8115");
    assert!(
        max_2_err.to_string().contains("8115")
            || max_2_err
                .to_string()
                .to_ascii_lowercase()
                .contains("overflow"),
        "expected SQL Server 8115 arithmetic overflow error, got: {max_2_err}"
    );

    let max_swallowed = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let _earlier = tx
                    .insert::<IdentityItem>(CreateIdentityItemInput {
                        label: "rollback-int-exhaustion".to_owned(),
                    })
                    .await?;
                let _ = tx
                    .insert::<IdentityIntMaxItem>(CreateIdentityIntMaxItemInput {
                        label: "past-int-max-tx".to_owned(),
                    })
                    .await
                    .expect_err("exhausted INT IDENTITY must fail inside transaction");
                Ok::<(), graphql_orm::graphql::errors::OrmPublicError>(())
            })
        })
        .await;
    assert!(
        max_swallowed.is_err(),
        "swallowed INT IDENTITY exhaustion must refuse transaction commit"
    );

    // Confirm ZERO earlier IdentityItem rows leaked out of any of the 4 poisoned transactions.
    let leaked_items = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityItems",
            &[],
        )
        .await?;
    assert_eq!(
        leaked_items[0].try_get::<i64, _>(0)?,
        0,
        "all earlier inserts from poisoned transactions must have rolled back"
    );

    // 7. L2: `create_acknowledge = true` combined with `auto_generated = "mssql_identity"`.
    let gql_schema: IdentitySchema = schema_builder(database.clone()).finish();
    let sdl = gql_schema.sdl();
    let ack_input_block = sdl
        .split("input CreateIdentityAckItemInput {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("CreateIdentityAckItemInput in SDL");
    assert!(
        !ack_input_block.contains("id:"),
        "CreateIdentityAckItemInput must omit IDENTITY pk: {ack_input_block}"
    );
    let ack_result_block = sdl
        .split("type IdentityAckItemResult {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("IdentityAckItemResult in SDL");
    assert!(
        ack_result_block.contains("replayed: Boolean!"),
        "IdentityAckItemResult must include replayed field: {ack_result_block}"
    );

    // First call inserts row id=1 and reports replayed=false.
    let ack_first = gql_schema
        .execute(
            r#"mutation {
                createIdentityAckItem(input: { code: "idem-1", label: "first-attempt" }) {
                    success
                    replayed
                    error
                    identityAckItem { id code label }
                }
            }"#,
        )
        .await;
    assert!(ack_first.errors.is_empty(), "{:?}", ack_first.errors);
    let ack_first_json = ack_first.data.into_json()?;
    assert_eq!(
        ack_first_json["createIdentityAckItem"]["success"],
        serde_json::json!(true)
    );
    assert_eq!(
        ack_first_json["createIdentityAckItem"]["replayed"],
        serde_json::json!(false)
    );
    assert_eq!(
        ack_first_json["createIdentityAckItem"]["identityAckItem"]["id"],
        serde_json::json!(1)
    );
    assert_eq!(
        ack_first_json["createIdentityAckItem"]["identityAckItem"]["label"],
        serde_json::json!("first-attempt")
    );

    // Replay with the same idempotency code skips INSERT, replays id=1, reports replayed=true.
    let ack_replay = gql_schema
        .execute(
            r#"mutation {
                createIdentityAckItem(input: { code: "idem-1", label: "retry-ignored" }) {
                    success
                    replayed
                    error
                    identityAckItem { id code label }
                }
            }"#,
        )
        .await;
    assert!(ack_replay.errors.is_empty(), "{:?}", ack_replay.errors);
    let ack_replay_json = ack_replay.data.into_json()?;
    assert_eq!(
        ack_replay_json["createIdentityAckItem"]["success"],
        serde_json::json!(true)
    );
    assert_eq!(
        ack_replay_json["createIdentityAckItem"]["replayed"],
        serde_json::json!(true)
    );
    assert_eq!(
        ack_replay_json["createIdentityAckItem"]["identityAckItem"]["id"],
        serde_json::json!(1)
    );
    assert_eq!(
        ack_replay_json["createIdentityAckItem"]["identityAckItem"]["label"],
        serde_json::json!("first-attempt")
    );
    assert_eq!(
        *ack_hook.before_ids.lock().expect("before lock"),
        vec![String::new(), String::new()],
        "Before hook must see empty id on both initial create and replay"
    );
    assert_eq!(
        *ack_hook.after_ids.lock().expect("after lock"),
        vec!["1".to_owned()],
        "After hook must run once on initial create (with real id=1) and be skipped on replay"
    );
    let ack_rows = database
        .pool()
        .fetch_rows(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM dbo.GraphqlOrmIdentityAckItems",
            &[],
        )
        .await?;
    assert_eq!(
        ack_rows[0].try_get::<i64, _>(0)?,
        1,
        "replayed create must not insert a duplicate row"
    );

    server.cleanup()?;
    Ok(())
}
