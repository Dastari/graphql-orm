//! Regression tests for #1101: sensitive field values (both primary-key and
//! non-key) must be redacted in mutation-hook `event.changes`, `event.id`,
//! `event.before_state`, and `event.after_state` across every mutation kind
//! for both repository-only and GraphQL-generated entities, on SQLite,
//! PostgreSQL, and SQL Server.
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "mssql"))),
    all(feature = "mssql", not(any(feature = "sqlite", feature = "postgres")))
))]

#[cfg(feature = "mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use std::sync::{Arc, Mutex};

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(
    not(feature = "mssql"),
    repository_entity(
        table = "repo_sensitive_pk_records",
        plural = "RepoSensitivePkRecords",
        default_sort = "id ASC",
        upsert = "slug"
    )
)]
#[cfg_attr(
    feature = "mssql",
    repository_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "repo_sensitive_pk_records",
        plural = "RepoSensitivePkRecords",
        default_sort = "id ASC",
        upsert = "slug"
    )
)]
struct RepoSensitivePkRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false, sensitive)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    slug: String,
    #[filterable(type = "string")]
    cohort: String,
    #[graphql_orm(db_column = "secret_col", sensitive)]
    secret_token: String,
    note: String,
}

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(
    not(feature = "mssql"),
    repository_entity(
        table = "repo_sensitive_field_records",
        plural = "RepoSensitiveFieldRecords",
        default_sort = "id ASC",
        upsert = "slug"
    )
)]
#[cfg_attr(
    feature = "mssql",
    repository_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "repo_sensitive_field_records",
        plural = "RepoSensitiveFieldRecords",
        default_sort = "id ASC",
        upsert = "slug"
    )
)]
struct RepoSensitiveFieldRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    slug: String,
    #[filterable(type = "string")]
    cohort: String,
    #[graphql_orm(db_column = "secret_col", sensitive)]
    secret_token: String,
    note: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "gql_sensitive_pk_records",
        plural = "GqlSensitivePkRecords",
        default_sort = "id ASC",
        upsert = "slug"
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "gql_sensitive_pk_records",
        plural = "GqlSensitivePkRecords",
        default_sort = "id ASC",
        upsert = "slug"
    )
)]
struct GqlSensitivePkRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false, sensitive)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    slug: String,
    #[filterable(type = "string")]
    cohort: String,
    #[graphql_orm(db_column = "secret_col", sensitive)]
    secret_token: String,
    note: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "gql_sensitive_field_records",
        plural = "GqlSensitiveFieldRecords",
        default_sort = "id ASC",
        upsert = "secret_col"
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "gql_sensitive_field_records",
        plural = "GqlSensitiveFieldRecords",
        default_sort = "id ASC",
        upsert = "secret_col"
    )
)]
struct GqlSensitiveFieldRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    #[graphql_orm(db_column = "secret_col", sensitive)]
    secret_token: String,
    #[filterable(type = "string")]
    cohort: String,
    note: String,
}

#[cfg(not(feature = "mssql"))]
schema_roots! {
    query_custom_ops: [],
    entities: [GqlSensitivePkRecord, GqlSensitiveFieldRecord],
}

#[cfg(feature = "mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [GqlSensitivePkRecord, GqlSensitiveFieldRecord],
    query_custom_ops: [],
    entities: [GqlSensitivePkRecord, GqlSensitiveFieldRecord],
}

#[derive(Clone, Default)]
struct RecordingHook {
    events: Arc<Mutex<Vec<MutationEvent>>>,
}

impl MutationHook for RecordingHook {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _mutation: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.events.lock().expect("hook lock").push(event.clone());
            Ok(())
        })
    }
}

struct Harness {
    db: Database,
    hook: RecordingHook,
    #[cfg(feature = "postgres")]
    _pg: owned_postgres::OwnedPostgres,
    #[cfg(feature = "mssql")]
    _mssql: owned_mssql::OwnedSqlServer,
}

impl Harness {
    async fn new(label: &str) -> Self {
        let hook = RecordingHook::default();
        #[cfg(feature = "sqlite")]
        let mut db = {
            let _ = label;
            Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
                .await
                .expect("connect sqlite")
        };
        #[cfg(feature = "postgres")]
        let (_pg, mut db) = {
            let pg = owned_postgres::OwnedPostgres::start(label).expect("start owned postgres");
            let db = Database::<PostgresBackend>::connect_postgres(&pg.url)
                .await
                .expect("connect owned postgres");
            (pg, db)
        };
        #[cfg(feature = "mssql")]
        let (_mssql, mut db) = {
            let _ = label;
            let server = owned_mssql::OwnedSqlServer::start()
                .await
                .expect("start owned mssql");
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &server.connection_string,
            )
            .await
            .expect("connect owned mssql pool");
            let db = Database::<MssqlBackend>::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build();
            (server, db)
        };

        for sql in create_table_statements() {
            <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), sql, &[])
                .await
                .expect("create table");
        }
        db.set_mutation_hook(hook.clone());
        Self {
            db,
            hook,
            #[cfg(feature = "postgres")]
            _pg,
            #[cfg(feature = "mssql")]
            _mssql,
        }
    }

    fn take_events(&self) -> Vec<MutationEvent> {
        std::mem::take(&mut *self.hook.events.lock().expect("hook lock"))
    }
}

fn create_table_statements() -> &'static [&'static str] {
    #[cfg(feature = "mssql")]
    {
        &[
            "CREATE TABLE repo_sensitive_pk_records (id NVARCHAR(255) PRIMARY KEY, slug NVARCHAR(255) NOT NULL UNIQUE, cohort NVARCHAR(255) NOT NULL, secret_col NVARCHAR(255) NOT NULL, note NVARCHAR(255) NOT NULL)",
            "CREATE TABLE repo_sensitive_field_records (id NVARCHAR(255) PRIMARY KEY, slug NVARCHAR(255) NOT NULL UNIQUE, cohort NVARCHAR(255) NOT NULL, secret_col NVARCHAR(255) NOT NULL, note NVARCHAR(255) NOT NULL)",
            "CREATE TABLE gql_sensitive_pk_records (id NVARCHAR(255) PRIMARY KEY, slug NVARCHAR(255) NOT NULL UNIQUE, cohort NVARCHAR(255) NOT NULL, secret_col NVARCHAR(255) NOT NULL, note NVARCHAR(255) NOT NULL)",
            "CREATE TABLE gql_sensitive_field_records (id NVARCHAR(255) PRIMARY KEY, secret_col NVARCHAR(255) NOT NULL UNIQUE, cohort NVARCHAR(255) NOT NULL, note NVARCHAR(255) NOT NULL)",
        ]
    }
    #[cfg(not(feature = "mssql"))]
    {
        &[
            "CREATE TABLE repo_sensitive_pk_records (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, cohort TEXT NOT NULL, secret_col TEXT NOT NULL, note TEXT NOT NULL)",
            "CREATE TABLE repo_sensitive_field_records (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, cohort TEXT NOT NULL, secret_col TEXT NOT NULL, note TEXT NOT NULL)",
            "CREATE TABLE gql_sensitive_pk_records (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, cohort TEXT NOT NULL, secret_col TEXT NOT NULL, note TEXT NOT NULL)",
            "CREATE TABLE gql_sensitive_field_records (id TEXT PRIMARY KEY, secret_col TEXT NOT NULL UNIQUE, cohort TEXT NOT NULL, note TEXT NOT NULL)",
        ]
    }
}

fn assert_events_redacted(
    events: &[MutationEvent],
    operation: &str,
    action: ChangeAction,
    expected_rows: usize,
    expect_redacted_id: bool,
    expected_sensitive_change_fields: &[&str],
    forbidden_substrings: &[&str],
) {
    assert_eq!(
        events.len(),
        expected_rows * 2,
        "{operation}: expected {expected_rows} Before + {expected_rows} After events, got {}",
        events.len()
    );
    for phase in [MutationPhase::Before, MutationPhase::After] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.phase == phase && event.action == action)
                .count(),
            expected_rows,
            "{operation}: wrong count for {phase:?}/{action:?}"
        );
    }

    for event in events {
        if expect_redacted_id {
            assert_eq!(
                event.id, "[redacted]",
                "{operation} ({:?}): sensitive PK event.id must be redacted",
                event.phase
            );
        } else {
            assert_ne!(
                event.id, "[redacted]",
                "{operation} ({:?}): non-sensitive PK event.id must stay intact",
                event.phase
            );
        }

        for expected_field in expected_sensitive_change_fields {
            let change = event
                .changes
                .iter()
                .find(|change| change.field == *expected_field)
                .unwrap_or_else(|| {
                    panic!(
                        "{operation} ({:?}): expected change entry for sensitive field `{expected_field}`, got {:?}",
                        event.phase, event.changes
                    )
                });
            assert_eq!(
                change.value,
                SqlValue::String("[redacted]".to_string()),
                "{operation} ({:?}): sensitive field `{expected_field}` must be redacted in event.changes",
                event.phase
            );
        }

        for change in &event.changes {
            let rendered = format!("{:?}", change.value);
            for forbidden in forbidden_substrings {
                assert!(
                    !rendered.contains(forbidden),
                    "{operation} ({:?}): event.changes field `{}` leaked `{forbidden}`: {rendered}",
                    event.phase,
                    change.field
                );
            }
        }

        for state in [&event.before_state, &event.after_state]
            .into_iter()
            .flatten()
        {
            let rendered = state.as_json().to_string();
            for forbidden in forbidden_substrings {
                assert!(
                    !rendered.contains(forbidden),
                    "{operation} ({:?}): event state leaked `{forbidden}`: {rendered}",
                    event.phase
                );
            }
            assert!(
                state.downcast_ref::<RepoSensitivePkRecord>().is_none()
                    && state.downcast_ref::<RepoSensitiveFieldRecord>().is_none()
                    && state.downcast_ref::<GqlSensitivePkRecord>().is_none()
                    && state.downcast_ref::<GqlSensitiveFieldRecord>().is_none(),
                "{operation} ({:?}): redacted hook state must not retain raw entity for downcast",
                event.phase
            );
        }
    }
}

async fn run_repository_only_redaction_suite(harness: &Harness) {
    let db = &harness.db;
    let forbidden = ["sealed-pk-", "top-secret-"];

    // 1. Repository-only entity with sensitive PK AND sensitive non-key field (renamed db_column).
    for (id, slug, cohort, secret) in [
        ("sealed-pk-1", "slug-1", "single", "top-secret-1"),
        ("sealed-pk-2", "slug-2", "bulk", "top-secret-2"),
        ("sealed-pk-3", "slug-3", "rest", "top-secret-3"),
    ] {
        RepoSensitivePkRecord::insert(
            db,
            CreateRepoSensitivePkRecordInput {
                id: id.into(),
                slug: slug.into(),
                cohort: cohort.into(),
                secret_token: secret.into(),
                note: "created".into(),
            },
        )
        .await
        .expect("repo insert");
    }
    let insert_events = harness.take_events();
    assert_events_redacted(
        &insert_events,
        "repo pk insert",
        ChangeAction::Created,
        3,
        true,
        &["id", "secret_col"],
        &forbidden,
    );
    assert!(
        insert_events[0]
            .changes
            .iter()
            .any(|c| c.field == "note" && c.value == SqlValue::String("created".into())),
        "non-sensitive field value should remain unredacted"
    );

    // update_by_id touching sensitive non-key field + non-sensitive field
    RepoSensitivePkRecord::update_by_id(
        db,
        &"sealed-pk-1".to_string(),
        UpdateRepoSensitivePkRecordInput {
            secret_token: Some("top-secret-updated-1".into()),
            note: Some("updated-by-id".into()),
            ..Default::default()
        },
    )
    .await
    .expect("repo update_by_id")
    .expect("row exists");
    let update_events = harness.take_events();
    assert_events_redacted(
        &update_events,
        "repo pk update_by_id",
        ChangeAction::Updated,
        1,
        true,
        &["secret_col"],
        &forbidden,
    );
    assert!(
        update_events[0]
            .changes
            .iter()
            .any(|c| c.field == "note" && c.value == SqlValue::String("updated-by-id".into()))
    );

    // update_where touching sensitive non-key field
    let updated = RepoSensitivePkRecord::update_where(
        db,
        RepoSensitivePkRecordWhereInput {
            cohort: Some(StringFilter {
                eq: Some("bulk".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        UpdateRepoSensitivePkRecordInput {
            secret_token: Some("top-secret-bulk".into()),
            note: Some("updated-where".into()),
            ..Default::default()
        },
    )
    .await
    .expect("repo update_where");
    assert_eq!(updated, 1);
    assert_events_redacted(
        &harness.take_events(),
        "repo pk update_where",
        ChangeAction::Updated,
        1,
        true,
        &["secret_col"],
        &forbidden,
    );

    // upsert (create branch)
    let upsert_created = RepoSensitivePkRecord::upsert(
        db,
        CreateRepoSensitivePkRecordInput {
            id: "sealed-pk-4".into(),
            slug: "slug-4".into(),
            cohort: "rest".into(),
            secret_token: "top-secret-upsert-create".into(),
            note: "upsert-created".into(),
        },
    )
    .await
    .expect("repo upsert create");
    assert_eq!(upsert_created.action, ChangeAction::Created);
    assert_events_redacted(
        &harness.take_events(),
        "repo pk upsert create",
        ChangeAction::Created,
        1,
        true,
        &["id", "secret_col"],
        &forbidden,
    );

    // upsert (update branch)
    let upsert_updated = RepoSensitivePkRecord::upsert(
        db,
        CreateRepoSensitivePkRecordInput {
            id: "sealed-pk-4-ignored".into(),
            slug: "slug-4".into(),
            cohort: "rest".into(),
            secret_token: "top-secret-upsert-update".into(),
            note: "upsert-updated".into(),
        },
    )
    .await
    .expect("repo upsert update");
    assert_eq!(upsert_updated.action, ChangeAction::Updated);
    assert_events_redacted(
        &harness.take_events(),
        "repo pk upsert update",
        ChangeAction::Updated,
        1,
        true,
        &["secret_col"],
        &forbidden,
    );

    // delete_by_id
    assert!(
        RepoSensitivePkRecord::delete_by_id(db, &"sealed-pk-1".to_string())
            .await
            .expect("repo delete_by_id")
    );
    assert_events_redacted(
        &harness.take_events(),
        "repo pk delete_by_id",
        ChangeAction::Deleted,
        1,
        true,
        &[],
        &forbidden,
    );

    // delete_where
    let deleted_where = RepoSensitivePkRecord::delete_where(
        db,
        RepoSensitivePkRecordWhereInput {
            cohort: Some(StringFilter {
                eq: Some("bulk".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .expect("repo delete_where");
    assert_eq!(deleted_where, 1);
    assert_events_redacted(
        &harness.take_events(),
        "repo pk delete_where",
        ChangeAction::Deleted,
        1,
        true,
        &[],
        &forbidden,
    );

    // delete_all (2 remaining rows: sealed-pk-3 and sealed-pk-4)
    let deleted_all = RepoSensitivePkRecord::delete_all(db)
        .await
        .expect("repo delete_all");
    assert_eq!(deleted_all, 2);
    assert_events_redacted(
        &harness.take_events(),
        "repo pk delete_all",
        ChangeAction::Deleted,
        2,
        true,
        &[],
        &forbidden,
    );

    // 2. Repository-only entity with non-sensitive PK and sensitive non-key field:
    // event.id must remain intact while secret_col is redacted.
    RepoSensitiveFieldRecord::insert(
        db,
        CreateRepoSensitiveFieldRecordInput {
            id: "public-pk-1".into(),
            slug: "pub-slug-1".into(),
            cohort: "alpha".into(),
            secret_token: "top-secret-field-1".into(),
            note: "plain-note".into(),
        },
    )
    .await
    .expect("repo field insert");
    let field_insert = harness.take_events();
    assert_events_redacted(
        &field_insert,
        "repo non-key insert",
        ChangeAction::Created,
        1,
        false,
        &["secret_col"],
        &["top-secret-"],
    );
    assert!(field_insert.iter().all(|e| e.id == "public-pk-1"));

    RepoSensitiveFieldRecord::update_by_id(
        db,
        &"public-pk-1".to_string(),
        UpdateRepoSensitiveFieldRecordInput {
            secret_token: Some("top-secret-field-2".into()),
            ..Default::default()
        },
    )
    .await
    .expect("repo field update_by_id")
    .expect("row exists");
    assert_events_redacted(
        &harness.take_events(),
        "repo non-key update_by_id",
        ChangeAction::Updated,
        1,
        false,
        &["secret_col"],
        &["top-secret-"],
    );

    assert_eq!(
        RepoSensitiveFieldRecord::delete_all(db)
            .await
            .expect("repo field delete_all"),
        1
    );
    assert_events_redacted(
        &harness.take_events(),
        "repo non-key delete_all",
        ChangeAction::Deleted,
        1,
        false,
        &[],
        &["top-secret-"],
    );
}

async fn run_graphql_generated_redaction_suite(harness: &Harness) {
    let db = &harness.db;
    let schema = schema_builder(db.clone())
        .data(AuthSubject::new("test-actor"))
        .finish();
    let forbidden = ["gql-sealed-", "gql-secret-"];

    // 1. GraphQL entity with sensitive PK + sensitive non-key field.
    for (id, slug, cohort, secret) in [
        ("gql-sealed-1", "gql-slug-1", "single", "gql-secret-1"),
        ("gql-sealed-2", "gql-slug-2", "bulk", "gql-secret-2"),
        ("gql-sealed-3", "gql-slug-3", "bulk", "gql-secret-3"),
    ] {
        let query = format!(
            r#"mutation {{
                createGqlSensitivePkRecord(input: {{
                    id: "{id}",
                    slug: "{slug}",
                    cohort: "{cohort}",
                    secretToken: "{secret}",
                    note: "created"
                }}) {{ success error }}
            }}"#
        );
        let response = schema.execute(query).await;
        assert!(
            response.errors.is_empty(),
            "create errors: {:?}",
            response.errors
        );
    }
    let create_events = harness.take_events();
    assert_events_redacted(
        &create_events,
        "graphql pk create",
        ChangeAction::Created,
        3,
        true,
        &["id", "secret_col"],
        &forbidden,
    );
    assert!(
        create_events[0]
            .changes
            .iter()
            .any(|c| c.field == "note" && c.value == SqlValue::String("created".into()))
    );

    // GraphQL update (single row)
    let response = schema
        .execute(
            r#"mutation {
                updateGqlSensitivePkRecord(
                    id: "gql-sealed-1",
                    input: { secretToken: "gql-secret-upd-1", note: "updated" }
                ) { success error }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "update errors: {:?}",
        response.errors
    );
    assert_events_redacted(
        &harness.take_events(),
        "graphql pk update",
        ChangeAction::Updated,
        1,
        true,
        &["secret_col"],
        &forbidden,
    );

    // GraphQL updateMany (2 rows sharing a sensitive PK -> verifies Admitted::Rows has no "[redacted]" collision!)
    let response = schema
        .execute(
            r#"mutation {
                updateGqlSensitivePkRecords(
                    where: { cohort: { eq: "bulk" } },
                    input: { secretToken: "gql-secret-bulk", note: "bulk-updated" }
                ) { success affectedCount error }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "updateMany errors: {:?}",
        response.errors
    );
    let json = response.data.into_json().expect("json");
    assert_eq!(json["updateGqlSensitivePkRecords"]["affectedCount"], 2);
    assert_events_redacted(
        &harness.take_events(),
        "graphql pk updateMany",
        ChangeAction::Updated,
        2,
        true,
        &["secret_col"],
        &forbidden,
    );

    // GraphQL upsert (create branch)
    let response = schema
        .execute(
            r#"mutation {
                upsertGqlSensitivePkRecord(input: {
                    id: "gql-sealed-4",
                    slug: "gql-slug-4",
                    cohort: "upsert",
                    secretToken: "gql-secret-upsert-create",
                    note: "upsert-new"
                }) { success error }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "upsert create errors: {:?}",
        response.errors
    );
    assert_events_redacted(
        &harness.take_events(),
        "graphql pk upsert create",
        ChangeAction::Created,
        1,
        true,
        &["id", "secret_col"],
        &forbidden,
    );

    // GraphQL upsert (update branch)
    let response = schema
        .execute(
            r#"mutation {
                upsertGqlSensitivePkRecord(input: {
                    id: "gql-sealed-4-unused",
                    slug: "gql-slug-4",
                    cohort: "upsert",
                    secretToken: "gql-secret-upsert-update",
                    note: "upsert-upd"
                }) { success error }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "upsert update errors: {:?}",
        response.errors
    );
    assert_events_redacted(
        &harness.take_events(),
        "graphql pk upsert update",
        ChangeAction::Updated,
        1,
        true,
        &["secret_col"],
        &forbidden,
    );

    // GraphQL delete (single row)
    let response = schema
        .execute(r#"mutation { deleteGqlSensitivePkRecord(id: "gql-sealed-1") { success error } }"#)
        .await;
    assert!(
        response.errors.is_empty(),
        "delete errors: {:?}",
        response.errors
    );
    assert_events_redacted(
        &harness.take_events(),
        "graphql pk delete",
        ChangeAction::Deleted,
        1,
        true,
        &[],
        &forbidden,
    );

    // GraphQL deleteMany (2 bulk rows with sensitive PK)
    let response = schema
        .execute(
            r#"mutation {
                deleteGqlSensitivePkRecords(where: { cohort: { eq: "bulk" } }) {
                    success deletedCount error
                }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "deleteMany errors: {:?}",
        response.errors
    );
    let json = response.data.into_json().expect("json");
    assert_eq!(json["deleteGqlSensitivePkRecords"]["deletedCount"], 2);
    assert_events_redacted(
        &harness.take_events(),
        "graphql pk deleteMany",
        ChangeAction::Deleted,
        2,
        true,
        &[],
        &forbidden,
    );

    // Repository delete_all on GraphQL entity (remaining upsert row)
    let deleted = GqlSensitivePkRecord::delete_all(db)
        .await
        .expect("graphql entity delete_all");
    assert_eq!(deleted, 1);
    assert_events_redacted(
        &harness.take_events(),
        "graphql entity delete_all",
        ChangeAction::Deleted,
        1,
        true,
        &[],
        &forbidden,
    );

    // 2. GraphQL entity with non-sensitive PK and sensitive upsert conflict key!
    // Proves Admitted::NewRow conflict-key verification succeeds AND hook changes are still redacted.
    let response = schema
        .execute(
            r#"mutation {
                upsertGqlSensitiveFieldRecord(input: {
                    id: "public-gql-1",
                    secretToken: "gql-secret-conflict-key",
                    cohort: "alpha",
                    note: "first"
                }) { success error }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "sensitive conflict-key upsert create errors: {:?}",
        response.errors
    );
    let upsert_create_events = harness.take_events();
    assert_events_redacted(
        &upsert_create_events,
        "graphql sensitive conflict-key upsert create",
        ChangeAction::Created,
        1,
        false,
        &["secret_col"],
        &["gql-secret-"],
    );
    assert!(upsert_create_events.iter().all(|e| e.id == "public-gql-1"));

    let response = schema
        .execute(
            r#"mutation {
                upsertGqlSensitiveFieldRecord(input: {
                    id: "public-gql-ignored",
                    secretToken: "gql-secret-conflict-key",
                    cohort: "alpha",
                    note: "second"
                }) { success error }
            }"#,
        )
        .await;
    assert!(
        response.errors.is_empty(),
        "sensitive conflict-key upsert update errors: {:?}",
        response.errors
    );
    let upsert_update_events = harness.take_events();
    assert_events_redacted(
        &upsert_update_events,
        "graphql sensitive conflict-key upsert update",
        ChangeAction::Updated,
        1,
        false,
        &[],
        &["gql-secret-"],
    );
    assert!(upsert_update_events.iter().all(|e| e.id == "public-gql-1"));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sensitive_fields_are_redacted_in_hook_changes_sqlite() {
    let harness = Harness::new("sensitive-hook-sqlite").await;
    run_repository_only_redaction_suite(&harness).await;
    run_graphql_generated_redaction_suite(&harness).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires Docker for test-owned PostgreSQL"]
async fn sensitive_fields_are_redacted_in_hook_changes_postgres() {
    let harness = Harness::new("sensitive-hook-postgres").await;
    run_repository_only_redaction_suite(&harness).await;
    run_graphql_generated_redaction_suite(&harness).await;
}

#[cfg(feature = "mssql")]
#[tokio::test]
#[ignore = "requires Docker for test-owned SQL Server"]
async fn sensitive_fields_are_redacted_in_hook_changes_mssql() {
    let harness = Harness::new("sensitive-hook-mssql").await;
    run_repository_only_redaction_suite(&harness).await;
    run_graphql_generated_redaction_suite(&harness).await;
}
