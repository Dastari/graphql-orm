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
            // Repository-only entities with sensitive fields drop the typed row
            // from EntityState (preserving main's behavior), while GraphQL
            // entities retain typed before::<T>() / after::<T>() access alongside
            // the redacted JSON view.
            assert!(
                state.downcast_ref::<RepoSensitivePkRecord>().is_none()
                    && state.downcast_ref::<RepoSensitiveFieldRecord>().is_none(),
                "{operation} ({:?}): redacted repository-only hook state must not retain raw entity for downcast",
                event.phase
            );
            if event.entity_name == "GqlSensitivePkRecord" {
                assert!(
                    state.downcast_ref::<GqlSensitivePkRecord>().is_some(),
                    "{operation} ({:?}): GraphQL entity state must retain typed row",
                    event.phase
                );
            } else if event.entity_name == "GqlSensitiveFieldRecord" {
                assert!(
                    state.downcast_ref::<GqlSensitiveFieldRecord>().is_some(),
                    "{operation} ({:?}): GraphQL entity state must retain typed row",
                    event.phase
                );
            }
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

#[cfg(feature = "sqlite")]
mod sqlite_extended_coverage {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[serde(rename_all = "camelCase")]
    #[graphql_entity(
        backend = "sqlite",
        table = "sensitive_ack_snapshots",
        plural = "SensitiveAckSnapshots",
        default_sort = "id ASC",
        upsert = "slug",
        upsert_acknowledge = true
    )]
    struct SensitiveAckSnapshot {
        #[primary_key]
        #[graphql_orm(auto_generated = false, sensitive)]
        #[filterable(type = "string")]
        #[sortable]
        id: String,
        #[unique]
        #[filterable(type = "string")]
        slug: String,
        sequence: i64,
        #[graphql_orm(sensitive)]
        secret_digest: String,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[serde(rename_all(serialize = "kebab-case", deserialize = "camelCase"))]
    #[graphql_entity(
        backend = "sqlite",
        table = "serde_serialize_rename_records",
        plural = "SerdeSerializeRenameRecords",
        default_sort = "id ASC"
    )]
    struct SerdeSerializeRenameRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        id: String,
        #[graphql_orm(sensitive)]
        #[serde(rename(serialize = "wire_secret_alias", deserialize = "in_secret_alias"))]
        primary_secret: String,
        #[graphql_orm(sensitive)]
        #[serde(rename(deserialize = "in_only_alias"))]
        secondary_secret: String,
        note: String,
    }

    #[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
    #[repository_entity(
        backend = "sqlite",
        table = "composite_sensitive_key_records",
        plural = "CompositeSensitiveKeyRecords",
        default_sort = "tenant ASC, token_id ASC",
        repository_mutations = true
    )]
    struct CompositeSensitiveKeyRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        tenant: String,
        #[primary_key]
        #[graphql_orm(auto_generated = false, sensitive)]
        #[filterable(type = "string")]
        #[sortable]
        token_id: String,
        note: String,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "retained_sensitive_logs",
        plural = "RetainedSensitiveLogs",
        default_sort = "id ASC",
        append_only = true,
        retention_purge = "retained_sensitive_logs.purge"
    )]
    struct RetainedSensitiveLog {
        #[primary_key]
        #[graphql_orm(auto_generated = false, sensitive)]
        #[filterable(type = "string")]
        #[sortable]
        id: String,
        #[filterable(type = "string")]
        cohort: String,
        #[graphql_orm(sensitive)]
        secret_payload: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [SensitiveAckSnapshot, SerdeSerializeRenameRecord, RetainedSensitiveLog],
    }

    type TypedReadRecord = (MutationPhase, Option<String>, Option<String>);

    #[derive(Clone, Default)]
    struct AckAndVerifyHook {
        events: Arc<Mutex<Vec<MutationEvent>>>,
        acknowledged_count: Arc<Mutex<usize>>,
        typed_reads: Arc<Mutex<Vec<TypedReadRecord>>>,
    }

    impl MutationHook for AckAndVerifyHook {
        fn on_mutation<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            mutation: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                self.events.lock().unwrap().push(event.clone());
                if event.entity_name == "SensitiveAckSnapshot" {
                    // Documented `?` pattern from runtime-and-writes.md
                    let before = event.before::<SensitiveAckSnapshot>()?;
                    let after = event.after::<SensitiveAckSnapshot>()?;
                    self.typed_reads.lock().unwrap().push((
                        event.phase.clone(),
                        before.map(|row| row.secret_digest.clone()),
                        after.map(|row| row.secret_digest.clone()),
                    ));
                    if event.phase == MutationPhase::Before
                        && let Some(current) = before
                    {
                        let incoming_seq = event
                            .changes
                            .iter()
                            .find(|c| c.field == "sequence")
                            .and_then(|c| match c.value {
                                SqlValue::Int(v) => Some(v),
                                _ => None,
                            });
                        if incoming_seq == Some(current.sequence)
                            && mutation.can_acknowledge_without_write()
                        {
                            mutation.acknowledge_without_write()?;
                            *self.acknowledged_count.lock().unwrap() += 1;
                        }
                    }
                }
                Ok(())
            })
        }
    }

    impl SetDeleteEntity for GqlSensitivePkRecord {}

    struct AllowRetentionPolicy;

    impl EntityPolicy<SqliteBackend> for AllowRetentionPolicy {
        fn can_access_entity<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database<SqliteBackend>,
            _entity_name: &'static str,
            _policy_key: Option<&'static str>,
            _access: EntityAccessKind,
            _surface: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    #[tokio::test]
    async fn typed_hook_state_and_upsert_acknowledge_succeed_for_sensitive_graphql_entity() {
        let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("connect");
        <DefaultBackend as WriteBackend>::execute_with_binds(
            db.pool(),
            "CREATE TABLE sensitive_ack_snapshots (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, sequence INTEGER NOT NULL, secret_digest TEXT NOT NULL)",
            &[],
        )
        .await
        .expect("create table");
        let hook = AckAndVerifyHook::default();
        db.set_mutation_hook(hook.clone());

        let schema = schema_builder(db.clone())
            .data(AuthSubject::new("ack-actor"))
            .finish();

        // 1. Initial upsert (create branch)
        let create = schema
            .execute(
                r#"mutation {
                    upsertSensitiveAckSnapshot(input: {
                        id: "ack-pk-1",
                        slug: "node-a",
                        sequence: 1,
                        secretDigest: "raw-digest-1"
                    }) { success action error }
                }"#,
            )
            .await;
        assert!(create.errors.is_empty(), "{create:?}");
        let json = create.data.into_json().unwrap();
        assert_eq!(json["upsertSensitiveAckSnapshot"]["success"], true);

        // 2. Idempotent retry with same sequence triggers acknowledge_without_write()
        let retry = schema
            .execute(
                r#"mutation {
                    upsertSensitiveAckSnapshot(input: {
                        id: "ack-pk-ignored",
                        slug: "node-a",
                        sequence: 1,
                        secretDigest: "raw-digest-1"
                    }) { success action error }
                }"#,
            )
            .await;
        assert!(retry.errors.is_empty(), "{retry:?}");
        let json = retry.data.into_json().unwrap();
        assert_eq!(json["upsertSensitiveAckSnapshot"]["success"], true);
        assert!(json["upsertSensitiveAckSnapshot"]["action"].is_null());
        assert_eq!(*hook.acknowledged_count.lock().unwrap(), 1);

        // 3. Advancing sequence updates the row
        let update = schema
            .execute(
                r#"mutation {
                    upsertSensitiveAckSnapshot(input: {
                        id: "ack-pk-ignored",
                        slug: "node-a",
                        sequence: 2,
                        secretDigest: "raw-digest-2"
                    }) { success action error }
                }"#,
            )
            .await;
        assert!(update.errors.is_empty(), "{update:?}");

        // Verify typed reads saw the real unredacted host struct values
        let typed = hook.typed_reads.lock().unwrap().clone();
        assert!(typed.contains(&(MutationPhase::After, None, Some("raw-digest-1".into()))));
        assert!(typed.contains(&(
            MutationPhase::After,
            Some("raw-digest-1".into()),
            Some("raw-digest-2".into()),
        )));

        // Verify event.id, event.changes, and EntityState::as_json() are all redacted
        let events = hook.events.lock().unwrap().clone();
        assert!(!events.is_empty());
        for event in &events {
            assert_eq!(event.id, "[redacted]");
            for change in &event.changes {
                let rendered = format!("{:?}", change.value);
                assert!(!rendered.contains("ack-pk-"), "leaked pk: {rendered}");
                assert!(
                    !rendered.contains("raw-digest-"),
                    "leaked secret: {rendered}"
                );
            }
            for state in [&event.before_state, &event.after_state]
                .into_iter()
                .flatten()
            {
                let json = state.as_json();
                assert_eq!(json["id"], "[redacted]");
                assert_eq!(json["secretDigest"], "[redacted]");
                let rendered = json.to_string();
                assert!(!rendered.contains("ack-pk-"));
                assert!(!rendered.contains("raw-digest-"));
            }
        }
    }

    #[tokio::test]
    async fn serde_serialize_rename_and_rename_all_are_redacted_in_hook_state() {
        let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("connect");
        <DefaultBackend as WriteBackend>::execute_with_binds(
            db.pool(),
            "CREATE TABLE serde_serialize_rename_records (id TEXT PRIMARY KEY, primary_secret TEXT NOT NULL, secondary_secret TEXT NOT NULL, note TEXT NOT NULL)",
            &[],
        )
        .await
        .expect("create table");
        let hook = RecordingHook::default();
        db.set_mutation_hook(hook.clone());

        let schema = schema_builder(db.clone())
            .data(AuthSubject::new("serde-actor"))
            .finish();
        let response = schema
            .execute(
                r#"mutation {
                    createSerdeSerializeRenameRecord(input: {
                        id: "serde-1",
                        primarySecret: "top-primary-secret",
                        secondarySecret: "top-secondary-secret",
                        note: "plain"
                    }) { success error }
                }"#,
            )
            .await;
        assert!(response.errors.is_empty(), "{response:?}");

        let events = hook.events.lock().unwrap().clone();
        let after = events
            .iter()
            .find(|e| e.phase == MutationPhase::After)
            .expect("after event");
        let state = after.after_state.as_ref().expect("after state");
        let json = state.as_json();
        assert_eq!(json["wire_secret_alias"], "[redacted]");
        assert_eq!(json["secondary-secret"], "[redacted]");
        assert_eq!(json["note"], "plain");
        let rendered = json.to_string();
        assert!(!rendered.contains("top-primary-secret"));
        assert!(!rendered.contains("top-secondary-secret"));

        // Typed accessor still returns the real host row
        let typed = after
            .after::<SerdeSerializeRenameRecord>()
            .expect("typed after")
            .expect("row present");
        assert_eq!(typed.primary_secret, "top-primary-secret");
        assert_eq!(typed.secondary_secret, "top-secondary-secret");
    }

    #[tokio::test]
    async fn mutation_context_composite_key_set_delete_and_retention_purge_redaction() {
        let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("connect");
        db.set_entity_policy(AllowRetentionPolicy);
        for ddl in [
            "CREATE TABLE gql_sensitive_pk_records (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, cohort TEXT NOT NULL, secret_col TEXT NOT NULL, note TEXT NOT NULL)",
            "CREATE TABLE composite_sensitive_key_records (tenant TEXT NOT NULL, token_id TEXT NOT NULL, note TEXT NOT NULL, PRIMARY KEY (tenant, token_id))",
        ] {
            <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), ddl, &[])
                .await
                .expect("create table");
        }
        let retention_plan = db
            .schema()
            .plan_migration_to_entities(
                "sensitive-retention-v1",
                "install retained_sensitive_logs with retention context",
                &[RetainedSensitiveLog::metadata()],
            )
            .await
            .expect("plan retention migration");
        db.schema()
            .apply_migration(&retention_plan, ApplyOptions::default())
            .await
            .expect("apply retention migration");
        let hook = RecordingHook::default();
        db.set_mutation_hook(hook.clone());

        // 1. MutationContext in-context insert / update_by_id / delete_by_id
        db.transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.insert::<GqlSensitivePkRecord>(CreateGqlSensitivePkRecordInput {
                    id: "tx-secret-pk-1".into(),
                    slug: "tx-slug-1".into(),
                    cohort: "tx".into(),
                    secret_token: "tx-secret-val-1".into(),
                    note: "in-tx".into(),
                })
                .await
                .map_err(OrmPublicError::from)?;
                tx.update_by_id::<GqlSensitivePkRecord>(
                    &"tx-secret-pk-1".to_string(),
                    UpdateGqlSensitivePkRecordInput {
                        secret_token: Some("tx-secret-val-2".into()),
                        note: Some("in-tx-upd".into()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                tx.delete_by_id::<GqlSensitivePkRecord>(&"tx-secret-pk-1".to_string())
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("in-context transaction");

        let tx_events = std::mem::take(&mut *hook.events.lock().unwrap());
        assert_eq!(tx_events.len(), 6);
        for event in &tx_events {
            assert_eq!(event.id, "[redacted]");
            for change in &event.changes {
                let rendered = format!("{:?}", change.value);
                assert!(!rendered.contains("tx-secret-"));
            }
            for state in [&event.before_state, &event.after_state]
                .into_iter()
                .flatten()
            {
                assert!(!state.as_json().to_string().contains("tx-secret-"));
                assert!(state.downcast_ref::<GqlSensitivePkRecord>().is_some());
            }
        }

        // 2. Composite key with one sensitive part
        let key = CompositeSensitiveKeyRecordKey {
            tenant: "acme".into(),
            token_id: "comp-secret-1".into(),
        };
        CompositeSensitiveKeyRecord::insert(
            &db,
            CreateCompositeSensitiveKeyRecordInput {
                tenant: "acme".into(),
                token_id: "comp-secret-1".into(),
                note: "hello".into(),
            },
        )
        .await
        .expect("composite insert");
        CompositeSensitiveKeyRecord::update_by_key(
            &db,
            &key,
            UpdateCompositeSensitiveKeyRecordInput {
                note: Some("updated".into()),
            },
        )
        .await
        .expect("composite update");
        CompositeSensitiveKeyRecord::delete_by_key(&db, &key)
            .await
            .expect("composite delete");

        let comp_events = std::mem::take(&mut *hook.events.lock().unwrap());
        assert_eq!(comp_events.len(), 6);
        for event in &comp_events {
            assert_eq!(event.id, "[redacted]");
            for change in &event.changes {
                assert!(!format!("{:?}", change.value).contains("comp-secret-"));
            }
            for state in [&event.before_state, &event.after_state]
                .into_iter()
                .flatten()
            {
                assert!(!state.as_json().to_string().contains("comp-secret-"));
                assert_eq!(state.as_json()["tenant"], "acme");
            }
        }

        // 3. Set delete (delete_where_set_bounded) on sensitive GraphQL entity
        GqlSensitivePkRecord::insert(
            &db,
            CreateGqlSensitivePkRecordInput {
                id: "setdel-secret-pk-1".into(),
                slug: "setdel-slug-1".into(),
                cohort: "purge-me".into(),
                secret_token: "setdel-secret-val-1".into(),
                note: "to-delete".into(),
            },
        )
        .await
        .expect("insert for set_delete");
        hook.events.lock().unwrap().clear();

        let outcome = db
            .transaction(TransactionMode::StateMachine, |tx| {
                Box::pin(async move {
                    tx.delete_where_set_bounded::<GqlSensitivePkRecord>(
                        GqlSensitivePkRecordWhereInput {
                            cohort: Some(StringFilter {
                                eq: Some("purge-me".into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        MutationLimit::new(10)?,
                    )
                    .await
                    .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("set delete");
        assert_eq!(outcome, BoundedMutationOutcome::Applied { affected: 1 });
        let set_events = std::mem::take(&mut *hook.events.lock().unwrap());
        assert_eq!(set_events.len(), 2);
        for event in &set_events {
            assert_eq!(event.id, "[redacted]");
            let state = event.before_state.as_ref().expect("before state");
            assert!(!state.as_json().to_string().contains("setdel-secret-"));
            let typed = event
                .before::<GqlSensitivePkRecord>()
                .expect("typed before")
                .expect("row present");
            assert_eq!(typed.id, "setdel-secret-pk-1");
        }

        // 4. Retention purge on append-only entity with sensitive PK and payload
        RetainedSensitiveLog::insert(
            &db,
            CreateRetainedSensitiveLogInput {
                id: "ret-secret-pk-1".into(),
                cohort: "expired".into(),
                secret_payload: "ret-secret-payload-1".into(),
            },
        )
        .await
        .expect("insert retained");
        hook.events.lock().unwrap().clear();

        let purged = db
            .retention_transaction(|maintenance| {
                Box::pin(async move {
                    maintenance
                        .purge::<RetainedSensitiveLog>(
                            RetainedSensitiveLogWhereInput {
                                cohort: Some(StringFilter {
                                    eq: Some("expired".into()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            MutationLimit::new(10)?,
                        )
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("retention purge");
        assert_eq!(purged, RetentionPurgeOutcome::Purged { affected: 1 });
        let ret_events = std::mem::take(&mut *hook.events.lock().unwrap());
        assert_eq!(ret_events.len(), 2);
        for event in &ret_events {
            assert_eq!(event.id, "[redacted]");
            let state = event.before_state.as_ref().expect("before state");
            assert!(!state.as_json().to_string().contains("ret-secret-"));
            let typed = event
                .before::<RetainedSensitiveLog>()
                .expect("typed before")
                .expect("row present");
            assert_eq!(typed.secret_payload, "ret-secret-payload-1");
        }
    }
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
