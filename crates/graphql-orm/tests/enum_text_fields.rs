// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
//! `#[graphql_orm(enum_text)]`: a closed GraphQL enum stored as its value names
//! (#1588).
//!
//! SQLite runs directly. PostgreSQL and SQL Server use a test-owned container:
//!
//! ```sh
//! cargo test -p graphql-orm --no-default-features --features postgres --test enum_text_fields -- --include-ignored
//! cargo test -p graphql-orm --no-default-features --features mssql --test enum_text_fields -- --include-ignored
//! ```

use graphql_orm::async_graphql;
use graphql_orm::futures::{StreamExt, future::BoxFuture};
use graphql_orm::graphql::orm::{
    BackupValueKind, DatabaseBackend, SchemaModel, SqlValue, build_migration_plan,
};
use graphql_orm::prelude::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "support/graphql_case.rs"]
mod graphql_case;
use graphql_case::{argument_name as a, field_name as f, resolver_name as r};

#[cfg(feature = "_mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The serde spelling differs from the GraphQL one on purpose: the column
/// holds GraphQL names. The enum implements no database trait.
#[derive(
    async_graphql::Enum, serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq,
)]
#[serde(rename_all = "kebab-case")]
enum TicketStage {
    Open,
    InReview,
    #[graphql(name = "SIGNED_OFF")]
    Done,
}
use TicketStage::{Done, InReview, Open};

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(
        table = "enum_tickets",
        plural = "EnumTickets",
        keyset = "stage asc, id asc",
        aggregate = true,
        index(name = "ix_enum_tickets_stage", columns = ["stage", "id"])
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "enum_tickets",
        plural = "EnumTickets",
        keyset = "stage asc, id asc",
        aggregate = true,
        index(name = "ix_enum_tickets_stage", columns = ["stage", "id"])
    )
)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_orm(conditional_index(
        name = "uidx_enum_tickets_open_title",
        columns = ["title"],
        unique = true,
        predicate_field = "stage",
        predicate_values = ["OPEN"]
    ))
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_orm(conditional_index(
        name = "uidx_enum_tickets_previous",
        columns = ["id"],
        unique = true,
        predicate_field = "previous",
        predicate_not_null = true
    ))
)]
#[graphql_orm(projection(
    name = "TicketStageProjection",
    fields = [id, stage, previous],
    private = true
))]
struct EnumTicket {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    title: String,
    #[graphql_orm(enum_text, default = "'OPEN'")]
    #[filterable]
    #[sortable]
    stage: TicketStage,
    #[graphql_orm(enum_text, db_column = "previous_stage")]
    #[filterable(type = "enum")]
    #[sortable]
    previous: Option<TicketStage>,
    #[graphql_orm(version, default = "0")]
    version: i64,
}

/// An enum column inside a unique upsert target.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(
        table = "enum_stage_limits",
        plural = "EnumStageLimits",
        unique_composite = "region,stage",
        upsert = "region,stage"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "enum_stage_limits",
        plural = "EnumStageLimits",
        unique_composite = "region,stage",
        upsert = "region,stage"
    )
)]
struct EnumStageLimit {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    region: String,
    #[graphql_orm(enum_text)]
    #[filterable]
    stage: TicketStage,
    #[unique]
    #[graphql_orm(enum_text)]
    marker: Option<TicketStage>,
    maximum: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(table = "hidden_stages", plural = "HiddenStages")
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "hidden_stages",
        plural = "HiddenStages"
    )
)]
struct HiddenStage {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(enum_text, non_exportable, filter = "public")]
    #[filterable]
    internal: TicketStage,
    #[graphql_orm(enum_text, read = false)]
    #[graphql(skip)]
    #[input_only]
    written: Option<TicketStage>,
}

/// A table that stored the enum in a `json` field before.
#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    repository_entity(backend = "sqlite", table = "former_json_tickets")
)]
#[cfg_attr(
    feature = "postgres",
    repository_entity(backend = "postgres", table = "former_json_tickets")
)]
#[cfg_attr(
    feature = "_mssql",
    repository_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.former_json_tickets"
    )
)]
struct FormerJsonTicket {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    id: i64,
    #[graphql_orm(enum_text)]
    #[filterable]
    stage: TicketStage,
    #[graphql_orm(enum_text)]
    previous: Option<TicketStage>,
}

/// An existing code-page column with the database's default collation.
#[cfg(feature = "_mssql")]
#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "mssql",
    schema_policy = "external_writable",
    table = "dbo.varchar_tickets",
    unique_composite = "region,stage",
    upsert = "region,stage"
)]
struct VarcharTicket {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    id: i64,
    region: String,
    #[graphql_orm(enum_text, mssql_type = "VARCHAR(20)")]
    #[filterable]
    stage: TicketStage,
    #[graphql_orm(enum_text, mssql_type = "VARCHAR(20)")]
    #[filterable]
    previous: Option<TicketStage>,
}

#[cfg(not(feature = "_mssql"))]
schema_roots! {
    query_custom_ops: [],
    entities: [EnumTicket, EnumStageLimit],
    client_metadata: true,
}
#[cfg(feature = "_mssql")]
schema_roots! {
    schema_policy: "external_writable",
    query_custom_ops: [],
    entities: [EnumTicket, EnumStageLimit],
    client_metadata: true,
}

/// Records the bound value of every `stage` change.
#[derive(Clone, Default)]
struct StageChanges(Arc<Mutex<Vec<SqlValue>>>);

impl MutationHook for StageChanges {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _mutation: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase == MutationPhase::Before {
                self.0.lock().expect("changes").extend(
                    event
                        .changes
                        .iter()
                        .filter(|change| change.field == "stage")
                        .map(|change| change.value.clone()),
                );
            }
            Ok(())
        })
    }
}

/// A transform sees the enum itself, not its stored text.
struct ReopenReviewed;

impl WriteInputTransform for ReopenReviewed {
    fn before_create<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if let Some(input) = input.downcast_mut::<CreateEnumTicketInput>()
                && input.title == "transformed"
            {
                input.previous = Some(input.stage);
                input.stage = Open;
            }
            Ok(())
        })
    }
}

struct Fixture {
    db: Database,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Fixture {
    fn finish(self) -> TestResult {
        #[cfg(feature = "_mssql")]
        {
            let Self { db, mut owner } = self;
            drop(db);
            owner.cleanup()?;
        }
        Ok(())
    }
}

const BACKEND: DatabaseBackend = if cfg!(feature = "sqlite") {
    DatabaseBackend::Sqlite
} else if cfg!(feature = "postgres") {
    DatabaseBackend::Postgres
} else {
    DatabaseBackend::Mssql
};

fn target() -> SchemaModel {
    SchemaModel::from_entities(&[EnumTicket::metadata(), EnumStageLimit::metadata()])
}

#[cfg(not(feature = "_mssql"))]
async fn empty_database() -> TestResult<Database> {
    #[cfg(feature = "sqlite")]
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?;
    #[cfg(feature = "postgres")]
    let db = Database::new(owned_postgres::OwnedPostgres::pool("enum-text", 4).await?);
    Ok(db)
}

#[cfg(not(feature = "_mssql"))]
async fn migrate(db: &Database) -> TestResult {
    let entities = [EnumTicket::metadata(), EnumStageLimit::metadata()];
    let plan = db
        .schema()
        .plan_migration_to_entities("enum-text-init", "enum text test", &entities)
        .await?;
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    let again = db
        .schema()
        .plan_migration_to_entities("enum-text-again", "enum text test", &entities)
        .await?;
    assert!(again.statements.is_empty(), "{:?}", again.statements);
    Ok(())
}

async fn fixture() -> TestResult<Fixture> {
    #[cfg(not(feature = "_mssql"))]
    let db = empty_database().await?;
    #[cfg(not(feature = "_mssql"))]
    migrate(&db).await?;
    // The rendered DDL creates the tables; introspection must then agree.
    #[cfg(feature = "_mssql")]
    let (db, owner) = {
        let owner = owned_mssql::OwnedSqlServer::start().await?;
        let empty = SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        };
        let plan = build_migration_plan(BACKEND, &empty, &target());
        owned_mssql::execute_batch(&owner.connection_string, &plan.statements.join(";\n")).await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        let live = graphql_orm::graphql::orm::introspect_mssql_schema(&pool).await?;
        let stage = live
            .tables
            .iter()
            .find(|table| table.table_name.contains("enum_tickets"))
            .and_then(|table| {
                table
                    .columns
                    .iter()
                    .find(|column| column.name.trim_matches(['[', ']']) == "stage")
            })
            .expect("introspected stage column");
        assert_eq!(
            stage.sql_type.to_ascii_uppercase(),
            "NVARCHAR(128) COLLATE LATIN1_GENERAL_100_BIN2"
        );
        let db = Database::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        (db, owner)
    };
    Ok(Fixture {
        db,
        #[cfg(feature = "_mssql")]
        owner,
    })
}

async fn execute(db: &Database, sql: &str) -> graphql_orm::Result<()> {
    <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), sql, &[]).await?;
    Ok(())
}

async fn graphql(db: &Database, query: &str) -> async_graphql::Response {
    schema_builder(db.clone())
        .data(AuthSubject::new("user-1"))
        .finish()
        .execute(query)
        .await
}

async fn data(db: &Database, query: &str) -> Value {
    let response = graphql(db, query).await;
    assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
    response.data.into_json().expect("json")
}

fn ticket(id: &str, stage: TicketStage, previous: Option<TicketStage>) -> CreateEnumTicketInput {
    CreateEnumTicketInput {
        id: id.to_owned(),
        title: id.to_owned(),
        stage,
        previous,
    }
}

async fn seed(db: &Database) -> graphql_orm::Result<()> {
    for input in [
        ticket("a", Open, None),
        ticket("b", InReview, Some(Open)),
        ticket("c", Done, Some(InReview)),
        ticket("d", Open, Some(Done)),
    ] {
        EnumTicket::insert(db, input).await?;
    }
    Ok(())
}

async fn ids(db: &Database, filter: &str, order: &str) -> Vec<String> {
    let (tickets, edges, node, id) = (r("enumTickets"), f("edges"), f("node"), f("id"));
    let result = data(
        db,
        &format!(
            "{{ {tickets}({}: {filter}, {}: [{order}]) {{ {edges} {{ {node} {{ {id} }} }} }} }}",
            a("where"),
            a("orderBy"),
        ),
    )
    .await;
    result[tickets][edges]
        .as_array()
        .expect("edges")
        .iter()
        .map(|edge| edge[node][id].as_str().expect("id").to_owned())
        .collect()
}

async fn graphql_writes_and_reads_the_enum(db: &Database) -> TestResult {
    let (id, title, stage, previous) = (f("id"), f("title"), f("stage"), f("previous"));
    let (create, update, input) = (r("createEnumTicket"), r("updateEnumTicket"), a("input"));
    let entity = f("enumTicket");
    let created = data(
        db,
        &format!(
            "mutation {{ {create}({input}: {{ {id}: \"g\", {title}: \"g\", {stage}: SIGNED_OFF, {previous}: IN_REVIEW }}) {{ {entity} {{ {stage} {previous} }} }} }}"
        ),
    )
    .await;
    assert_eq!(
        created[create][entity],
        json!({ stage: "SIGNED_OFF", previous: "IN_REVIEW" })
    );

    // Only this field, through a typed variable.
    let updated = schema_builder(db.clone()).data(AuthSubject::new("user-1"))
        .finish()
        .execute(
            async_graphql::Request::new(format!(
                "mutation ($stage: TicketStage!) {{ {update}({}: \"g\", {input}: {{ {stage}: $stage }}) {{ {entity} {{ {title} {stage} {previous} }} }} }}",
                a("id"),
            ))
            .variables(async_graphql::Variables::from_json(json!({ "stage": "OPEN" }))),
        )
        .await;
    assert!(updated.errors.is_empty(), "{:?}", updated.errors);
    assert_eq!(
        updated.data.into_json()?[update][entity],
        json!({ title: "g", stage: "OPEN", previous: "IN_REVIEW" })
    );
    // An explicit null clears it; leaving it out does not.
    let cleared = data(
        db,
        &format!(
            "mutation {{ {update}({}: \"g\", {input}: {{ {previous}: null }}) {{ {entity} {{ {stage} {previous} }} }} }}",
            a("id"),
        ),
    )
    .await;
    assert_eq!(
        cleared[update][entity],
        json!({ stage: "OPEN", previous: null })
    );

    // The Rust name, the serde spelling and another case are not values.
    for refused in ["DONE", "\"in-review\"", "Open"] {
        let response = graphql(
            db,
            &format!(
                "mutation {{ {update}({}: \"g\", {input}: {{ {stage}: {refused} }}) {{ {entity} {{ {stage} }} }} }}",
                a("id"),
            ),
        )
        .await;
        assert!(!response.errors.is_empty(), "{refused} must be refused");
    }
    let row = EnumTicket::find_by_id(db, &"g".to_owned())
        .await?
        .expect("row");
    assert_eq!((row.stage, row.previous), (Open, None));
    Ok(())
}

async fn the_column_holds_graphql_names(db: &Database) -> TestResult {
    EnumTicket::insert(db, ticket("stored", Done, Some(InReview))).await?;
    // Matches only when the exact text was stored.
    execute(
        db,
        "UPDATE enum_tickets SET title = 'seen' WHERE id = 'stored' AND stage = 'SIGNED_OFF' AND previous_stage = 'IN_REVIEW'",
    )
    .await?;
    let row = EnumTicket::find_by_id(db, &"stored".to_owned())
        .await?
        .expect("row");
    assert_eq!(row.title, "seen");
    assert_eq!((row.stage, row.previous), (Done, Some(InReview)));
    Ok(())
}

async fn filters_and_sorts(db: &Database) -> TestResult {
    let (id, stage, previous) = (f("id"), f("stage"), f("previous"));
    let (in_list, not_in, is_null) = (f("inList"), f("notIn"), f("isNull"));
    let (eq, ne, not, or) = (f("eq"), f("ne"), f("not"), f("or"));
    let by_id = format!("{{ {id}: ASC }}");
    for (filter, expected) in [
        (format!("{{ {stage}: {{ {eq}: OPEN }} }}"), vec!["a", "d"]),
        (format!("{{ {stage}: {{ {ne}: OPEN }} }}"), vec!["b", "c"]),
        (
            format!("{{ {stage}: {{ {in_list}: [SIGNED_OFF, IN_REVIEW] }} }}"),
            vec!["b", "c"],
        ),
        (format!("{{ {stage}: {{ {in_list}: [] }} }}"), vec![]),
        (
            format!("{{ {stage}: {{ {not_in}: [SIGNED_OFF] }} }}"),
            vec!["a", "b", "d"],
        ),
        (
            format!("{{ {stage}: {{ {not_in}: [] }} }}"),
            vec!["a", "b", "c", "d"],
        ),
        (
            format!("{{ {previous}: {{ {is_null}: true }} }}"),
            vec!["a"],
        ),
        (
            format!("{{ {previous}: {{ {is_null}: false }} }}"),
            vec!["b", "c", "d"],
        ),
        // A comparison with a null column is unknown, so `not` keeps it out.
        (
            format!("{{ {previous}: {{ {ne}: OPEN }} }}"),
            vec!["c", "d"],
        ),
        (
            format!("{{ {not}: {{ {previous}: {{ {eq}: OPEN }} }} }}"),
            vec!["c", "d"],
        ),
        (
            format!(
                "{{ {or}: [{{ {stage}: {{ {eq}: SIGNED_OFF }} }}, {{ {previous}: {{ {is_null}: true }} }}] }}"
            ),
            vec!["a", "c"],
        ),
    ] {
        assert_eq!(ids(db, &filter, &by_id).await, expected, "{filter}");
    }

    // By stored text: IN_REVIEW, OPEN, SIGNED_OFF, not by declaration.
    assert_eq!(
        ids(db, "{}", &format!("{{ {stage}: ASC }}, {{ {id}: ASC }}")).await,
        ["b", "a", "d", "c"]
    );
    assert_eq!(
        ids(db, "{}", &format!("{{ {stage}: DESC }}, {{ {id}: ASC }}")).await,
        ["c", "a", "d", "b"]
    );

    let typed = EnumTicket::find_many(
        db,
        EnumTicketWhereInput {
            stage: Some(EnumFilter {
                in_list: Some(vec![Done]),
                ..EnumFilter::default()
            }),
            ..EnumTicketWhereInput::default()
        },
    )
    .await?;
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].stage, Done);
    Ok(())
}

async fn keyset_pages_follow_the_stored_text(db: &Database) -> TestResult {
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = EnumTicket::keyset_page(
            db,
            EnumTicketWhereInput::default(),
            KeysetPageInput {
                limit: Some(1),
                after,
                include_total_count: false,
            },
        )
        .await?;
        seen.extend(page.edges.iter().map(|edge| edge.node.id.clone()));
        if !page.page_info.has_next_page {
            break;
        }
        after = page.page_info.end_cursor;
        assert!(seen.len() < 10, "keyset does not advance: {seen:?}");
    }
    assert_eq!(seen, ["b", "a", "d", "c"]);
    Ok(())
}

async fn projections_decode_the_enum(db: &Database) -> TestResult {
    let row = TicketStageProjection::find_by_id(db, &"c".to_owned())
        .await?
        .expect("projection");
    assert_eq!((row.stage, row.previous), (Done, Some(InReview)));
    Ok(())
}

async fn unknown_text_is_a_named_decode_error(db: &Database) -> TestResult {
    const MARKER: &str = "Unlisted-Marker";
    execute(
        db,
        &format!(
            "INSERT INTO enum_tickets (id, title, stage, previous_stage, version) VALUES ('bad', 'bad', '{MARKER}', NULL, 0)"
        ),
    )
    .await?;
    let error = EnumTicket::find_by_id(db, &"bad".to_owned())
        .await
        .expect_err("an unknown value must not decode");
    let text = format!("{error} {error:?}");
    assert!(
        text.contains(
            "entity `EnumTicket` field `stage`: the stored text is not a value of the GraphQL enum `TicketStage`"
        ),
        "{text}"
    );
    assert!(!text.contains(MARKER), "{text}");

    let (tickets, edges, node, stage) = (r("enumTickets"), f("edges"), f("node"), f("stage"));
    let response = graphql(
        db,
        &format!("{{ {tickets} {{ {edges} {{ {node} {{ {stage} }} }} }} }}"),
    )
    .await;
    let client = serde_json::to_string(&response)?;
    assert!(!response.errors.is_empty(), "{client}");
    for hidden in [MARKER, "stored text", "EnumTicket", "TicketStage"] {
        assert!(!client.contains(hidden), "{client}");
    }
    // Another case is another value.
    execute(
        db,
        "UPDATE enum_tickets SET stage = 'open' WHERE id = 'bad'",
    )
    .await?;
    assert!(EnumTicket::find_by_id(db, &"bad".to_owned()).await.is_err());
    execute(db, "DELETE FROM enum_tickets WHERE id = 'bad'").await?;
    Ok(())
}

/// Everything logged on this thread above the SQL Server driver, with every
/// field.
#[derive(Clone, Default)]
struct OrmLog(Arc<Mutex<String>>);

impl tracing::Subscriber for OrmLog {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    // The SQL Server driver traces each network packet and row of any query at
    // TRACE level, below what a host logs by default. Its other levels stay
    // captured, so they are checked for the stored text too.
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        !(metadata.target().starts_with("tiberius") && *metadata.level() == tracing::Level::TRACE)
    }
    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        attributes.record(&mut LogFields(&self.0));
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut LogFields(&self.0));
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut LogFields(&self.0));
    }
}

struct LogFields<'a>(&'a Mutex<String>);

impl tracing::field::Visit for LogFields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let mut log = self.0.lock().expect("log");
        log.push_str(&format!("{field}={value:?}\n"));
    }
}

/// Group keys carry the stored text without the entity's decoder, so they are
/// checked against the enum. MIN and MAX are refused.
async fn aggregates_check_the_stored_text(db: &Database) -> TestResult {
    const MARKER: &str = "Unlisted-Marker";
    let aggregate = r("enumTicketsAggregate");
    let (groups, metrics, value) = (f("groups"), f("metrics"), f("value"));
    let query = |field: &str, operator: &str| {
        format!(
            "{{ {aggregate}({}: 10, {}: [{field}], {}: [{{ {}: {operator}, {}: {field} }}]) {{ {groups} {{ {value} }} {metrics} {{ {value} }} }} }}",
            a("groupLimit"),
            a("groupBy"),
            a("metrics"),
            f("operator"),
            f("field"),
        )
    };
    let (stage, previous) = (f("stage"), f("previous"));
    let row = |key: Value, count: &str| json!({ &*groups: [{ &*value: key }], &*metrics: [{ &*value: count }] });
    assert_eq!(
        data(db, &query(stage, "COUNT")).await[&aggregate],
        json!([
            row(json!("IN_REVIEW"), "1"),
            row(json!("OPEN"), "2"),
            row(json!("SIGNED_OFF"), "1")
        ])
    );
    assert_eq!(
        data(db, &query(previous, "COUNT")).await[&aggregate],
        json!([
            row(json!(null), "0"),
            row(json!("IN_REVIEW"), "1"),
            row(json!("OPEN"), "1"),
            row(json!("SIGNED_OFF"), "1")
        ])
    );

    for (column, field, name) in [
        ("stage", EnumTicketAggregateField::Stage, "stage"),
        (
            "previous_stage",
            EnumTicketAggregateField::Previous,
            "previous",
        ),
    ] {
        assert!(EnumTicket::aggregate(db).min(field).is_err());
        assert!(EnumTicket::aggregate(db).max(field).is_err());
        let stored = if column == "stage" {
            "OPEN"
        } else {
            "SIGNED_OFF"
        };
        execute(
            db,
            &format!("UPDATE enum_tickets SET {column} = '{MARKER}' WHERE id = 'd'"),
        )
        .await?;
        let log = OrmLog::default();
        {
            let _log = tracing::subscriber::set_default(log.clone());
            for operator in ["COUNT", "MIN", "MAX"] {
                let response = graphql(db, &query(f(name), operator)).await;
                let client = serde_json::to_string(&response)?;
                assert!(!response.errors.is_empty(), "{client}");
                for hidden in [MARKER, "stored text", "TicketStage"] {
                    assert!(!client.contains(hidden), "{client}");
                }
                assert!(!format!("{response:?}").contains(MARKER));
            }
            let query = || EnumTicket::aggregate(db).group_by(field)?.count_rows();
            let mut errors = vec![query()?.fetch().await.expect_err("unknown group key")];
            if BACKEND != DatabaseBackend::Mssql {
                let options = graphql_orm::graphql::orm::AggregateGroupPageOptions {
                    order: graphql_orm::graphql::orm::AggregateGroupOrder::Binary,
                    exclude_blank: false,
                    context: "enum-text".to_owned(),
                };
                let page = query()?.fetch_group_page(options, None).await;
                errors.push(page.expect_err("unknown group key"));
            }
            for error in errors {
                let mut chain = format!("{error:?}");
                let mut source: Option<&dyn std::error::Error> = Some(&error);
                while let Some(error) = source {
                    chain.push_str(&format!("\n{error}"));
                    source = error.source();
                }
                assert!(
                    chain.contains(&format!(
                        "entity `EnumTicket` field `{name}`: the stored text is not a value of the GraphQL enum `TicketStage`"
                    )),
                    "{chain}"
                );
                assert!(!chain.contains(MARKER), "{chain}");
            }
        }
        let log = log.0.lock().expect("log").clone();
        assert!(!log.contains(MARKER), "{log}");
        execute(
            db,
            &format!("UPDATE enum_tickets SET {column} = '{stored}' WHERE id = 'd'"),
        )
        .await?;
    }
    Ok(())
}

async fn upsert_resolves_the_enum_in_its_conflict_key(db: &Database) -> TestResult {
    let (region, stage, marker, maximum) = (f("region"), f("stage"), f("marker"), f("maximum"));
    let (upsert, entity) = (r("upsertEnumStageLimit"), f("enumStageLimit"));
    for (value, limit, total) in [
        ("IN_REVIEW", 1, 1),
        ("IN_REVIEW", 2, 1),
        ("SIGNED_OFF", 3, 2),
    ] {
        let result = data(
            db,
            &format!(
                "mutation {{ {upsert}({}: {{ {region}: \"north\", {stage}: {value}, {marker}: {value}, {maximum}: {limit} }}) {{ {entity} {{ {stage} {marker} {maximum} }} }} }}",
                a("input"),
            ),
        )
        .await;
        assert_eq!(
            result[upsert][entity],
            json!({ stage: value, marker: value, maximum: limit })
        );
        let rows = EnumStageLimit::find_many(db, EnumStageLimitWhereInput::default()).await?;
        assert_eq!(rows.len(), total);
    }
    Ok(())
}

async fn compare_and_swap_matches_the_enum(db: &Database) -> TestResult {
    let expected = |stage| EnumTicketWhereInput {
        stage: Some(EnumFilter {
            eq: Some(stage),
            ..EnumFilter::default()
        }),
        ..EnumTicketWhereInput::default()
    };
    let to = |stage| UpdateEnumTicketInput {
        stage: Some(stage),
        ..UpdateEnumTicketInput::default()
    };
    let row = EnumTicket::insert(db, ticket("cas", Open, None)).await?;
    let swapped =
        EnumTicket::compare_and_swap(db, &row.id, 0, expected(Open), to(InReview)).await?;
    let ConditionalUpdateOutcome::Updated(swapped) = swapped else {
        panic!("a matching expectation updates");
    };
    assert_eq!((swapped.stage, swapped.version), (InReview, 1));
    let refused = EnumTicket::compare_and_swap(db, &row.id, 1, expected(Open), to(Done)).await?;
    assert!(!matches!(refused, ConditionalUpdateOutcome::Updated(_)));
    EnumTicket::delete_by_id(db, &row.id).await?;
    Ok(())
}

async fn defaults_transforms_hooks_and_events(base: &Database) -> TestResult {
    execute(
        base,
        "INSERT INTO enum_tickets (id, title, version) VALUES ('default', 'default', 0)",
    )
    .await?;
    let row = EnumTicket::find_by_id(base, &"default".to_owned())
        .await?
        .expect("row");
    assert_eq!(row.stage, TicketStage::Open);

    let changes = StageChanges::default();
    let mut db = base.clone();
    db.set_mutation_hook(changes.clone());
    db.set_write_input_transform(ReopenReviewed);
    let (changed, entity, stage, previous) = (
        r("enumTicketChanged"),
        f("enumTicket"),
        f("stage"),
        f("previous"),
    );
    let schema = schema_builder(db.clone())
        .data(AuthSubject::new("user-1"))
        .finish();
    let mut events = Box::pin(schema.execute_stream(format!(
        "subscription {{ {changed} {{ {entity} {{ {stage} {previous} }} }} }}"
    )));
    // Admit the subscription before writing.
    let early = tokio::time::timeout(Duration::from_millis(200), events.next()).await;
    assert!(early.is_err(), "{early:?}");
    let row = EnumTicket::insert(
        &db,
        CreateEnumTicketInput {
            title: "transformed".to_owned(),
            ..ticket("transformed", InReview, None)
        },
    )
    .await?;
    assert_eq!((row.stage, row.previous), (Open, Some(InReview)));
    let event = tokio::time::timeout(Duration::from_secs(5), events.next())
        .await?
        .expect("event");
    assert!(event.errors.is_empty(), "{:?}", event.errors);
    assert_eq!(
        event.data.into_json()?[changed][entity],
        json!({ stage: "OPEN", previous: "IN_REVIEW" })
    );
    EnumTicket::update_by_id(
        &db,
        &row.id,
        UpdateEnumTicketInput {
            stage: Some(Done),
            ..UpdateEnumTicketInput::default()
        },
    )
    .await?;
    assert_eq!(
        *changes.0.lock().expect("changes"),
        [
            SqlValue::String("OPEN".to_owned()),
            SqlValue::String("SIGNED_OFF".to_owned())
        ]
    );
    execute(
        base,
        "DELETE FROM enum_tickets WHERE id IN ('default', 'transformed')",
    )
    .await?;
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a test-owned database container"
)]
async fn enum_text_round_trips_through_every_generated_surface() -> TestResult {
    let fixture = fixture().await?;
    let db = &fixture.db;
    graphql_writes_and_reads_the_enum(db).await?;
    the_column_holds_graphql_names(db).await?;
    execute(db, "DELETE FROM enum_tickets").await?;
    seed(db).await?;
    filters_and_sorts(db).await?;
    keyset_pages_follow_the_stored_text(db).await?;
    projections_decode_the_enum(db).await?;
    unknown_text_is_a_named_decode_error(db).await?;
    aggregates_check_the_stored_text(db).await?;
    upsert_resolves_the_enum_in_its_conflict_key(db).await?;
    compare_and_swap_matches_the_enum(db).await?;
    defaults_transforms_hooks_and_events(db).await?;
    json_columns_migrate_with_the_documented_statements(db).await?;
    #[cfg(feature = "_mssql")]
    declared_varchar_columns_compare_exactly(db).await?;
    fixture.finish()
}

/// The statements of the migration notes, for a column written by a `json`
/// field: a JSON string under the enum's serde names.
async fn json_columns_migrate_with_the_documented_statements(db: &Database) -> TestResult {
    let (create, statements): (&str, &[&str]) = match BACKEND {
        DatabaseBackend::Sqlite => (
            "CREATE TABLE former_json_tickets (id INTEGER PRIMARY KEY NOT NULL, stage TEXT NOT NULL, previous TEXT)",
            &[
                r#"UPDATE former_json_tickets SET stage = CASE stage WHEN '"open"' THEN 'OPEN' WHEN '"in-review"' THEN 'IN_REVIEW' WHEN '"done"' THEN 'SIGNED_OFF' ELSE stage END"#,
                r#"UPDATE former_json_tickets SET previous = CASE previous WHEN '"open"' THEN 'OPEN' WHEN '"in-review"' THEN 'IN_REVIEW' WHEN '"done"' THEN 'SIGNED_OFF' ELSE previous END"#,
            ],
        ),
        DatabaseBackend::Postgres => (
            "CREATE TABLE former_json_tickets (id BIGINT PRIMARY KEY, stage JSONB NOT NULL, previous JSONB)",
            &[
                r#"ALTER TABLE former_json_tickets ALTER COLUMN stage TYPE TEXT USING CASE stage::text WHEN '"open"' THEN 'OPEN' WHEN '"in-review"' THEN 'IN_REVIEW' WHEN '"done"' THEN 'SIGNED_OFF' ELSE stage::text END"#,
                r#"ALTER TABLE former_json_tickets ALTER COLUMN previous TYPE TEXT USING CASE previous::text WHEN '"open"' THEN 'OPEN' WHEN '"in-review"' THEN 'IN_REVIEW' WHEN '"done"' THEN 'SIGNED_OFF' ELSE previous::text END"#,
            ],
        ),
        _ => (
            "CREATE TABLE dbo.former_json_tickets (id BIGINT NOT NULL PRIMARY KEY, stage NVARCHAR(MAX) NOT NULL, previous NVARCHAR(MAX) NULL)",
            &[
                r#"UPDATE dbo.former_json_tickets SET stage = CASE stage COLLATE Latin1_General_100_BIN2 WHEN N'"open"' THEN N'OPEN' WHEN N'"in-review"' THEN N'IN_REVIEW' WHEN N'"done"' THEN N'SIGNED_OFF' ELSE stage END"#,
                r#"UPDATE dbo.former_json_tickets SET previous = CASE previous COLLATE Latin1_General_100_BIN2 WHEN N'"open"' THEN N'OPEN' WHEN N'"in-review"' THEN N'IN_REVIEW' WHEN N'"done"' THEN N'SIGNED_OFF' ELSE previous END"#,
                "ALTER TABLE dbo.former_json_tickets ALTER COLUMN stage NVARCHAR(128) COLLATE Latin1_General_100_BIN2 NOT NULL",
                "ALTER TABLE dbo.former_json_tickets ALTER COLUMN previous NVARCHAR(128) COLLATE Latin1_General_100_BIN2 NULL",
            ],
        ),
    };
    execute(db, create).await?;
    execute(
        db,
        r#"INSERT INTO former_json_tickets (id, stage, previous) VALUES (1, '"open"', NULL), (2, '"done"', '"in-review"'), (3, '"OPEN"', NULL), (4, '"open"', 'null')"#,
    )
    .await?;
    for statement in statements {
        execute(db, statement).await?;
    }
    for (id, stage, previous) in [(1, Open, None), (2, Done, Some(InReview))] {
        let row = FormerJsonTicket::find_by_id(db, &id).await?.expect("row");
        assert_eq!((row.stage, row.previous), (stage, previous));
    }
    // A serde name without a mapping keeps its quotes, so it cannot become the
    // value with that GraphQL name. JSON null is no SQL NULL. Both fail a read.
    for (id, field) in [(3, "stage"), (4, "previous")] {
        let error = FormerJsonTicket::find_by_id(db, &id)
            .await
            .expect_err("an unmapped value must not decode");
        assert!(
            error.to_string().contains(&format!("field `{field}`")),
            "{error}"
        );
    }
    execute(
        db,
        r#"UPDATE former_json_tickets SET stage = 'OPEN' WHERE id = 3 AND stage = '"OPEN"'"#,
    )
    .await?;
    execute(
        db,
        "UPDATE former_json_tickets SET previous = NULL WHERE id = 4 AND previous = 'null'",
    )
    .await?;
    for id in [3, 4] {
        let row = FormerJsonTicket::find_by_id(db, &id).await?.expect("row");
        assert_eq!((row.stage, row.previous), (Open, None), "{id}");
    }

    // Nothing is left to change but the index of the filterable column, and
    // nothing at all once that exists.
    let plan = former_json_plan(db).await?;
    assert!(!plan.is_empty());
    for statement in &plan {
        assert!(statement.starts_with("CREATE INDEX"), "{plan:?}");
        execute(db, statement).await?;
    }
    let again = former_json_plan(db).await?;
    assert!(again.is_empty(), "{again:?}");
    Ok(())
}

async fn former_json_plan(db: &Database) -> TestResult<Vec<String>> {
    #[cfg(feature = "sqlite")]
    let live = graphql_orm::graphql::orm::introspect_sqlite_schema(db).await?;
    #[cfg(feature = "postgres")]
    let live = graphql_orm::graphql::orm::introspect_postgres_schema(db).await?;
    #[cfg(feature = "_mssql")]
    let live = graphql_orm::graphql::orm::introspect_mssql_schema(db.pool()).await?;
    let mut live = live;
    live.tables
        .retain(|table| table.table_name.contains("former_json_tickets"));
    let target = SchemaModel::from_entities(&[FormerJsonTicket::metadata()]);
    Ok(build_migration_plan(BACKEND, &live, &target).statements)
}

/// Filters stay exact on a case-insensitive column.
#[cfg(feature = "_mssql")]
async fn declared_varchar_columns_compare_exactly(db: &Database) -> TestResult {
    execute(
        db,
        "CREATE TABLE dbo.varchar_tickets (id BIGINT NOT NULL PRIMARY KEY, region NVARCHAR(450) NOT NULL, stage VARCHAR(20) COLLATE Latin1_General_CI_AI NOT NULL, previous VARCHAR(20) COLLATE SQL_Latin1_General_CP1_CI_AS NULL, UNIQUE (region, stage))",
    )
    .await?;
    let input = |id, previous| CreateVarcharTicketInput {
        id,
        region: "north".to_owned(),
        stage: Done,
        previous,
    };
    VarcharTicket::upsert(db, input(1, None)).await?;
    VarcharTicket::upsert(db, input(1, Some(Open))).await?;
    execute(
        db,
        "INSERT INTO dbo.varchar_tickets (id, region, stage) VALUES (2, N'south', 'signed_off')",
    )
    .await?;
    let filter = |filter| VarcharTicketWhereInput {
        stage: Some(filter),
        ..VarcharTicketWhereInput::default()
    };
    for matching in [
        EnumFilter {
            eq: Some(Done),
            ..EnumFilter::default()
        },
        EnumFilter {
            in_list: Some(vec![Done, Open]),
            ..EnumFilter::default()
        },
    ] {
        let rows = VarcharTicket::find_many(db, filter(matching)).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id, rows[0].previous), (1, Some(Open)));
    }
    Ok(())
}

/// Export from one database and restore into an empty one.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a test-owned database container"
)]
async fn backups_carry_the_stored_names() -> TestResult {
    use graphql_orm::graphql::orm::{BackupValue, GraphqlOrmBackupRuntime, RestoreContext};

    let source = empty_database().await?;
    migrate(&source).await?;
    seed(&source).await?;
    let entities = graphql_orm_entity_metadata();
    let schema = source.schema_snapshot("enum-text", &entities);
    let mut snapshot = source.begin_consistent_snapshot().await?;
    let mut rows = std::collections::BTreeMap::new();
    for descriptor in source.list_backup_entities(&entities) {
        let exported = source.export_table_rows(&mut snapshot, &descriptor).await?;
        rows.insert(descriptor.table_name, exported);
    }
    drop(snapshot);
    let third = rows["enum_tickets"]
        .iter()
        .find(|row| row.primary_key == "c")
        .expect("exported row");
    assert_eq!(
        third.values["stage"],
        BackupValue::String("SIGNED_OFF".to_owned())
    );
    assert_eq!(
        third.values["previous_stage"],
        BackupValue::String("IN_REVIEW".to_owned())
    );

    let restored = empty_database().await?;
    migrate(&restored).await?;
    restored
        .restore_backup_rows(
            &schema,
            &schema,
            &mut rows,
            &RestoreContext::empty_database(),
        )
        .await?;
    for (id, stage, previous) in [
        ("a", Open, None),
        ("b", InReview, Some(Open)),
        ("c", Done, Some(InReview)),
        ("d", Open, Some(Done)),
    ] {
        let row = EnumTicket::find_by_id(&restored, &id.to_owned())
            .await?
            .expect("restored row");
        assert_eq!((row.stage, row.previous), (stage, previous), "{id}");
    }
    Ok(())
}

/// The block of one type in the SDL.
fn sdl_type<'a>(sdl: &'a str, header: &str) -> &'a str {
    let start = sdl
        .find(&format!("{header} {{"))
        .unwrap_or_else(|| panic!("{header} is missing from the schema"));
    let length = sdl[start..].find("\n}").expect("closed type");
    &sdl[start..start + length]
}

#[test]
fn schema_shows_the_enum_in_every_position() {
    let sdl = async_graphql::Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .finish()
    .sdl();
    let (stage, previous) = (f("stage"), f("previous"));
    for (header, stage_type, previous_type) in [
        ("type EnumTicket", "TicketStage!", "TicketStage"),
        ("input CreateEnumTicketInput", "TicketStage!", "TicketStage"),
        ("input UpdateEnumTicketInput", "TicketStage", "TicketStage"),
        (
            "input EnumTicketWhereInput",
            "TicketStageEnumFilter",
            "TicketStageEnumFilter",
        ),
        (
            "input EnumTicketOrderByInput",
            "OrderDirection",
            "OrderDirection",
        ),
    ] {
        let block = sdl_type(&sdl, header);
        for (field, ty) in [(stage, stage_type), (previous, previous_type)] {
            assert!(
                block
                    .lines()
                    .any(|line| line.trim() == format!("{field}: {ty}")),
                "{field}: {ty} in {block}"
            );
        }
    }
    let filter = sdl_type(&sdl, "input TicketStageEnumFilter");
    let fields = filter.lines().skip(1).map(str::trim).collect::<Vec<_>>();
    assert_eq!(
        fields,
        [
            format!("{}: TicketStage", f("eq")),
            format!("{}: TicketStage", f("ne")),
            format!("{}: [TicketStage!]", f("inList")),
            format!("{}: [TicketStage!]", f("notIn")),
            format!("{}: Boolean", f("isNull")),
        ]
    );
    assert!(!sdl.contains("JSON"), "nothing falls back to JSON");
    let values = sdl_type(&sdl, "enum TicketStage");
    assert!(values.contains("SIGNED_OFF") && !values.contains("DONE"));
}

#[test]
fn columns_are_text_and_indexable() {
    let columns = &EnumTicket::metadata().fields;
    let expected = match BACKEND {
        DatabaseBackend::Mssql => "NVARCHAR(128) COLLATE Latin1_General_100_BIN2",
        _ => "TEXT",
    };
    for (name, nullable) in [("stage", false), ("previous_stage", true)] {
        let column = columns
            .iter()
            .find(|column| column.name == name)
            .expect("column");
        assert_eq!(column.sql_type, expected);
        assert_eq!(column.logical_type, BackupValueKind::String);
        assert_eq!(column.nullable, nullable);
        assert!(column.is_filterable && column.is_sortable);
    }
    let empty = SchemaModel {
        extensions: Vec::new(),
        tables: Vec::new(),
    };
    let sql = build_migration_plan(BACKEND, &empty, &target())
        .statements
        .join("\n");
    assert!(sql.contains("ix_enum_tickets_stage"), "{sql}");
    assert!(!sql.to_ascii_uppercase().contains("JSON"), "{sql}");
}

#[test]
fn semantic_metadata_declares_an_enum_field_and_filter() {
    use graphql_orm::graphql::orm::{GraphqlSemanticTypeKind, GraphqlSemanticTypeRef};
    let entity = EnumTicket::graphql_semantic_metadata().expect("metadata");
    let field = |name: &str| {
        entity
            .fields
            .iter()
            .find(|field| field.field_name == f(name))
            .expect("semantic field")
    };
    let kind = GraphqlSemanticTypeKind::Enum;
    assert_eq!(
        field("stage").type_ref,
        GraphqlSemanticTypeRef::named("TicketStage", kind, false)
    );
    assert_eq!(
        field("previous").type_ref,
        GraphqlSemanticTypeRef::named("TicketStage", kind, true)
    );
    let filter = field("stage").filter_input.as_ref().expect("filter");
    assert_eq!(
        *filter,
        EnumFilter::<TicketStage>::graphql_semantic_filter_input()
    );
    filter.validate().expect("valid contract");
}

/// Fields that the generated object does not show still name the enum in their
/// inputs.
#[test]
fn hidden_fields_declare_enum_inputs() {
    use graphql_orm::graphql::orm::{
        GraphqlGeneratedInputKind as Kind, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    };
    let entity = HiddenStage::graphql_semantic_metadata().expect("metadata");
    let internal = entity
        .generated_input_members
        .iter()
        .find(|member| member.kind == Kind::Where && member.field_name == f("internal"))
        .expect("host-only enum filter");
    assert_eq!(
        internal.filter_input.as_ref(),
        Some(&EnumFilter::<TicketStage>::graphql_semantic_filter_input())
    );
    for name in ["internal", "written"] {
        for (kind, nullable) in [(Kind::Create, name == "written"), (Kind::Update, true)] {
            let member = entity
                .generated_input_members
                .iter()
                .find(|member| member.kind == kind && member.field_name == f(name))
                .unwrap_or_else(|| panic!("{kind:?} {name}"));
            assert_eq!(
                member.type_ref,
                GraphqlSemanticTypeRef::named(
                    "TicketStage",
                    GraphqlSemanticTypeKind::Enum,
                    nullable
                ),
                "{kind:?} {name}"
            );
        }
    }
}

/// MIN and MAX would be the alphabetically first and last stored name.
#[test]
fn aggregate_metadata_offers_only_counts() {
    use graphql_orm::graphql::orm::{GraphqlAggregateOperator, GraphqlAggregateValueKind};
    let entity = EnumTicket::graphql_semantic_metadata().expect("metadata");
    for name in ["stage", "previous"] {
        let field = entity
            .fields
            .iter()
            .find(|field| field.field_name == f(name))
            .expect("field");
        assert!(field.groupable);
        assert_eq!(field.aggregate_operators, [GraphqlAggregateOperator::Count]);
        assert_eq!(
            field.aggregate_value_kind,
            Some(GraphqlAggregateValueKind::Count)
        );
    }
}

/// The runtime schema has no closed enum, so it must not show the column as a
/// plain string.
#[test]
fn runtime_schema_conversion_refuses_the_entity() {
    use graphql_orm::graphql::orm::{RuntimeSchema, RuntimeSchemaDiagnosticCode};
    for converted in [
        RuntimeSchema::from_static_entities(&[FormerJsonTicket::metadata()]),
        RuntimeSchema::from_static_entities_for_repository(&[FormerJsonTicket::metadata()]),
    ] {
        let diagnostics = converted.expect_err("enum_text is not represented");
        assert!(
            diagnostics.diagnostics().iter().any(|diagnostic| {
                diagnostic.code == RuntimeSchemaDiagnosticCode::UnsupportedCapability
                    && diagnostic.message.contains("enum_text columns")
            }),
            "{diagnostics:?}"
        );
    }
}
