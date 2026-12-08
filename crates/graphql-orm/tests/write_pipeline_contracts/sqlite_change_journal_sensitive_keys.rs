//! Regression tests ensuring SQLite change-journal entries retain real,
//! distinct primary keys for entities with `#[graphql_orm(sensitive)]` primary
//! keys while user-installed `MutationHook`s still receive redacted `event.id`
//! and `event.changes`, and GraphQL entities keep typed `before::<T>()` /
//! `after::<T>()` access.
#![cfg(all(
    feature = "sqlite",
    feature = "change-journal",
    not(any(feature = "postgres", feature = "_mssql"))
))]

use std::sync::{Arc, Mutex};

use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "journal_gql_sensitive_records",
    plural = "JournalGqlSensitiveRecords",
    default_sort = "id ASC"
)]
struct JournalGqlSensitiveRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false, sensitive)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(sensitive)]
    secret: String,
    note: String,
}

#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "sqlite",
    table = "journal_repo_sensitive_records",
    plural = "JournalRepoSensitiveRecords",
    default_sort = "id ASC"
)]
struct JournalRepoSensitiveRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false, sensitive)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(sensitive)]
    secret: String,
    note: String,
}

schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [JournalGqlSensitiveRecord],
}

type SeenIdRecord = (String, MutationPhase, ChangeAction, String);
type TypedReadRecord = (MutationPhase, Option<String>, Option<String>);

#[derive(Clone, Default)]
struct RecordingHook {
    seen_ids: Arc<Mutex<Vec<SeenIdRecord>>>,
    typed_gql_reads: Arc<Mutex<Vec<TypedReadRecord>>>,
}

impl MutationHook for RecordingHook {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _mutation: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.seen_ids.lock().unwrap().push((
                event.entity_name.to_string(),
                event.phase.clone(),
                event.action,
                event.id.clone(),
            ));
            if event.entity_name == "JournalGqlSensitiveRecord" {
                let before_id = event
                    .before::<JournalGqlSensitiveRecord>()?
                    .map(|row| row.id.clone());
                let after_id = event
                    .after::<JournalGqlSensitiveRecord>()?
                    .map(|row| row.id.clone());
                self.typed_gql_reads.lock().unwrap().push((
                    event.phase.clone(),
                    before_id,
                    after_id,
                ));
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn sqlite_change_journal_keeps_real_keys_for_sensitive_graphql_and_repository_entities() {
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("connect");
    for ddl in [
        "CREATE TABLE journal_gql_sensitive_records (id TEXT PRIMARY KEY, secret TEXT NOT NULL, note TEXT NOT NULL)",
        "CREATE TABLE journal_repo_sensitive_records (id TEXT PRIMARY KEY, secret TEXT NOT NULL, note TEXT NOT NULL)",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), ddl, &[])
            .await
            .expect("create table");
    }

    let hook = RecordingHook::default();
    db.set_mutation_hook(hook.clone());
    let db = db.with_change_journal();

    let mut metadata = graphql_orm_entity_metadata();
    metadata.push(JournalRepoSensitiveRecord::metadata());
    db.ensure_change_journal_recorder(&metadata)
        .await
        .expect("ensure change journal");

    let schema = schema_builder(db.clone())
        .data(AuthSubject::new("journal-test"))
        .finish();

    // GraphQL create (2 distinct rows), update, delete
    for (id, secret) in [("gql-pk-one", "sec-1"), ("gql-pk-two", "sec-2")] {
        let response = schema
            .execute(format!(
                r#"mutation {{ createJournalGqlSensitiveRecord(input: {{ id: "{id}", secret: "{secret}", note: "n" }}) {{ success error }} }}"#
            ))
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
    }
    let update_resp = schema
        .execute(
            r#"mutation { updateJournalGqlSensitiveRecord(id: "gql-pk-one", input: { note: "updated" }) { success error } }"#,
        )
        .await;
    assert!(update_resp.errors.is_empty(), "{update_resp:?}");
    let delete_resp = schema
        .execute(
            r#"mutation { deleteJournalGqlSensitiveRecord(id: "gql-pk-two") { success error } }"#,
        )
        .await;
    assert!(delete_resp.errors.is_empty(), "{delete_resp:?}");

    // Repository-only insert (2 distinct rows), update, delete
    for (id, secret) in [("repo-pk-one", "rsec-1"), ("repo-pk-two", "rsec-2")] {
        JournalRepoSensitiveRecord::insert(
            &db,
            CreateJournalRepoSensitiveRecordInput {
                id: id.to_string(),
                secret: secret.to_string(),
                note: "n".to_string(),
            },
        )
        .await
        .expect("repo insert");
    }
    JournalRepoSensitiveRecord::update_by_id(
        &db,
        &"repo-pk-one".to_string(),
        UpdateJournalRepoSensitiveRecordInput {
            secret: None,
            note: Some("updated".to_string()),
        },
    )
    .await
    .expect("repo update");
    JournalRepoSensitiveRecord::delete_by_id(&db, &"repo-pk-two".to_string())
        .await
        .expect("repo delete");

    let journal_rows: Vec<(String, String, String)> = graphql_orm::sqlx::query_as(
        "SELECT entity_name, action, primary_key FROM __graphql_orm_change_log ORDER BY rowid",
    )
    .fetch_all(db.pool())
    .await
    .expect("fetch change journal");

    assert_eq!(
        journal_rows,
        vec![
            (
                "JournalGqlSensitiveRecord".to_string(),
                "create".to_string(),
                "gql-pk-one".to_string(),
            ),
            (
                "JournalGqlSensitiveRecord".to_string(),
                "create".to_string(),
                "gql-pk-two".to_string(),
            ),
            (
                "JournalGqlSensitiveRecord".to_string(),
                "update".to_string(),
                "gql-pk-one".to_string(),
            ),
            (
                "JournalGqlSensitiveRecord".to_string(),
                "delete".to_string(),
                "gql-pk-two".to_string(),
            ),
            (
                "JournalRepoSensitiveRecord".to_string(),
                "create".to_string(),
                "repo-pk-one".to_string(),
            ),
            (
                "JournalRepoSensitiveRecord".to_string(),
                "create".to_string(),
                "repo-pk-two".to_string(),
            ),
            (
                "JournalRepoSensitiveRecord".to_string(),
                "update".to_string(),
                "repo-pk-one".to_string(),
            ),
            (
                "JournalRepoSensitiveRecord".to_string(),
                "delete".to_string(),
                "repo-pk-two".to_string(),
            ),
        ]
    );

    // Every hook-visible event.id must still be redacted.
    let seen_ids = hook.seen_ids.lock().unwrap().clone();
    assert!(!seen_ids.is_empty());
    for (entity, phase, action, id) in &seen_ids {
        assert_eq!(
            id, "[redacted]",
            "{entity} {action:?} ({phase:?}) leaked raw key to hook"
        );
    }

    // Typed before::<T>() / after::<T>() access must succeed for GraphQL entities.
    let typed = hook.typed_gql_reads.lock().unwrap().clone();
    assert!(
        typed.contains(&(MutationPhase::After, None, Some("gql-pk-one".to_string()))),
        "expected typed after state for create, got {typed:?}"
    );
    assert!(
        typed.contains(&(
            MutationPhase::After,
            Some("gql-pk-one".to_string()),
            Some("gql-pk-one".to_string()),
        )),
        "expected typed before+after state for update, got {typed:?}"
    );
    assert!(
        typed.contains(&(MutationPhase::After, Some("gql-pk-two".to_string()), None)),
        "expected typed before state for delete, got {typed:?}"
    );
}
