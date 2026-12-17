#![cfg(feature = "sqlite")]
//! Two root sets on one backend in one composed schema (#1616).
//!
//! An `external_read_only` set and a writable `managed` set both use SQLite,
//! each backed by its own database file holding a `notes` table of the same
//! name. Every generated resolver must reach its own set's handle: never a
//! handle looked up by backend type, never the other set's.

use std::str::FromStr;
use std::time::Duration;

use graphql_orm::async_graphql::{self, Context, Object, Request, Schema};
use graphql_orm::db::Database;
use graphql_orm::futures::StreamExt;
use graphql_orm::prelude::*;
use graphql_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "notes",
    plural = "ArchivedNotes",
    schema_policy = "external_read_only",
    default_sort = "id ASC"
)]
pub struct ArchivedNote {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub title: String,
    #[graphql(skip)]
    #[relation(target = "ArchivedTag", from = "id", to = "note_id", multiple)]
    pub tags: Vec<ArchivedTag>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "tags",
    plural = "ArchivedTags",
    schema_policy = "external_read_only",
    default_sort = "id ASC"
)]
pub struct ArchivedTag {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub note_id: String,
    pub label: String,
}

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "notes",
    plural = "LiveNotes",
    schema_policy = "managed",
    default_sort = "id ASC"
)]
pub struct LiveNote {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub title: String,
    #[graphql(skip)]
    #[relation(target = "LiveTag", from = "id", to = "note_id", multiple)]
    pub tags: Vec<LiveTag>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "tags",
    plural = "LiveTags",
    schema_policy = "managed",
    default_sort = "id ASC"
)]
pub struct LiveTag {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub note_id: String,
    pub label: String,
}

/// A handwritten root that names each root set's handle by type.
#[derive(Default)]
pub struct SourceProbe;

#[Object]
impl SourceProbe {
    async fn archive_source(&self, ctx: &Context<'_>) -> async_graphql::Result<String> {
        let db = request_root_set_database::<schema::archive::RootSet>(ctx)?;
        Ok(db.source_label().unwrap_or_default().to_owned())
    }

    async fn live_source(&self, ctx: &Context<'_>) -> async_graphql::Result<String> {
        let db = request_root_set_database::<schema::live::RootSet>(ctx)?;
        Ok(db.source_label().unwrap_or_default().to_owned())
    }
}

impl GraphqlRootFieldNames for SourceProbe {
    const ROOT_FIELD_NAMES: &'static [&'static str] = &["archiveSource", "liveSource"];
}

pub mod schema {
    use super::*;

    graphql_orm::compose_schema_roots! {
        root_sets: {
            archive: {
                backend: "sqlite",
                source_label: "archive",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                extra_query_types: [SourceProbe],
                entities: [ArchivedNote, ArchivedTag],
            },
            live: {
                backend: "sqlite",
                source_label: "live",
                schema_policy: "managed",
                generated_mutations: "all",
                generated_subscriptions: "all",
                entities: [LiveNote, LiveTag],
            },
        },
    }
}

/// A single-source schema: unchanged by multi-source composition.
pub mod single {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        schema_policy = "managed",
        table = "notes",
        plural = "SoloNotes",
        default_sort = "id ASC"
    )]
    pub struct SoloNote {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        pub title: String,
    }

    graphql_orm::schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        query_custom_ops: [],
        entities: [SoloNote],
    }
}

struct Sources {
    _dir: TempDir,
    archive_path: std::path::PathBuf,
    live_path: std::path::PathBuf,
}

struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Two database files, each with its own `notes` and `tags` rows.
async fn sources() -> Sources {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "graphql-orm-same-backend-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let archive_path = dir.join("archive.db");
    let live_path = dir.join("live.db");
    for (path, note, title, tag, label) in [
        (&archive_path, "a1", "archived one", "t1", "old"),
        (&live_path, "l1", "live one", "t2", "new"),
    ] {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
                    .expect("sqlite url")
                    .create_if_missing(true),
            )
            .await
            .expect("seed pool");
        for sql in [
            "CREATE TABLE notes (id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL)".to_owned(),
            "CREATE TABLE tags (id TEXT PRIMARY KEY NOT NULL, note_id TEXT NOT NULL, label TEXT NOT NULL)".to_owned(),
            format!("INSERT INTO notes (id, title) VALUES ('{note}', '{title}')"),
            format!("INSERT INTO tags (id, note_id, label) VALUES ('{tag}', '{note}', '{label}')"),
        ] {
            graphql_orm::sqlx::query(&sql)
                .execute(&pool)
                .await
                .expect("seed");
        }
        pool.close().await;
    }
    Sources {
        _dir: TempDir(dir),
        archive_path,
        live_path,
    }
}

async fn pool(path: &std::path::Path, read_only: bool) -> graphql_orm::sqlx::SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::from_str(&format!("sqlite://{}", path.display()))
                .expect("sqlite url")
                .read_only(read_only),
        )
        .await
        .expect("pool")
}

/// The archive's physically read-only handle.
async fn archive_db(sources: &Sources) -> Database<SqliteBackend> {
    Database::<SqliteBackend>::builder(pool(&sources.archive_path, true).await)
        .schema_policy(SchemaPolicy::ExternalReadOnly)
        .source_label("archive")
        .build()
}

/// The live, writable handle.
async fn live_db(sources: &Sources) -> Database<SqliteBackend> {
    Database::<SqliteBackend>::builder(pool(&sources.live_path, false).await)
        .schema_policy(SchemaPolicy::Managed)
        .source_label("live")
        .build()
}

async fn count_notes(path: &std::path::Path) -> i64 {
    let pool = pool(path, true).await;
    let (count,): (i64,) = graphql_orm::sqlx::query_as("SELECT COUNT(*) FROM notes")
        .fetch_one(&pool)
        .await
        .expect("count");
    pool.close().await;
    count
}

fn request(query: &str) -> Request {
    Request::new(query).data(AuthSubject::new("reader"))
}

fn ok_json(response: async_graphql::Response) -> serde_json::Value {
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().expect("json")
}

fn error_code(response: &async_graphql::Response) -> Option<String> {
    response.errors.first().and_then(|error| {
        error
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("code"))
            .map(|code| code.to_string().trim_matches('"').to_owned())
    })
}

#[tokio::test]
async fn each_root_set_reads_and_writes_only_its_own_source() {
    let sources = sources().await;
    let archive = archive_db(&sources).await;
    let live = live_db(&sources).await;
    let schema: schema::AppSchema = schema::try_schema_builder(schema::RootSetDatabases {
        archive: archive.clone(),
        live: live.clone(),
    })
    .expect("labelled handles admit")
    // A stray handle looked up by backend type must never be substituted.
    .data(live.clone().with_source_label("stray"))
    .finish();

    let data = ok_json(
        schema
            .execute(request(
                "{ archivedNotes { edges { node { id title tags { edges { node { label } } } } } } \
                   liveNotes { edges { node { id title tags { edges { node { label } } } } } } \
                   archivedNote(id: \"l1\") { id } \
                   liveNote(id: \"a1\") { id } \
                   archiveSource liveSource }",
            ))
            .await,
    );
    assert_eq!(
        data,
        serde_json::json!({
            "archivedNotes": { "edges": [{ "node": {
                "id": "a1", "title": "archived one",
                "tags": { "edges": [{ "node": { "label": "old" } }] },
            } }] },
            "liveNotes": { "edges": [{ "node": {
                "id": "l1", "title": "live one",
                "tags": { "edges": [{ "node": { "label": "new" } }] },
            } }] },
            "archivedNote": null,
            "liveNote": null,
            "archiveSource": "archive",
            "liveSource": "live",
        })
    );

    // The live set's Changed stream publishes on the live handle's senders.
    let mut changed =
        Box::pin(schema.execute_stream(request("subscription { liveNoteChanged { id } }")));
    // Poll once so the stream subscribes before the write; nothing is ready yet.
    assert!(
        tokio::time::timeout(Duration::from_millis(200), changed.next())
            .await
            .is_err(),
        "subscription was not admitted"
    );

    // A generated write reaches the live source only.
    let created = ok_json(
        schema
            .execute(request(
                "mutation { createLiveNote(input: { title: \"created\" }) { success liveNote { id title } } }",
            ))
            .await,
    );
    assert_eq!(
        created["createLiveNote"]["success"],
        serde_json::json!(true)
    );
    assert_eq!(
        created["createLiveNote"]["liveNote"]["title"],
        serde_json::json!("created")
    );
    let created_id = created["createLiveNote"]["liveNote"]["id"].clone();
    assert_eq!(count_notes(&sources.live_path).await, 2);
    assert_eq!(count_notes(&sources.archive_path).await, 1);

    let event = tokio::time::timeout(Duration::from_secs(5), changed.next())
        .await
        .expect("Changed event")
        .expect("stream item");
    assert_eq!(ok_json(event)["liveNoteChanged"]["id"], created_id);

    // The archive's generated reads still see only the archive.
    let data = ok_json(
        schema
            .execute(request("{ archivedNotes { edges { node { id } } } }"))
            .await,
    );
    assert_eq!(
        data,
        serde_json::json!({ "archivedNotes": { "edges": [{ "node": { "id": "a1" } }] } })
    );
    // The read-only set has no generated mutations.
    assert!(!schema.sdl().contains("createArchivedNote"));
}

#[tokio::test]
async fn startup_refuses_missing_swapped_or_mismatched_handles() {
    let sources = sources().await;
    let archive = archive_db(&sources).await;
    let live = live_db(&sources).await;

    let unlabelled = Database::<SqliteBackend>::builder(pool(&sources.archive_path, true).await)
        .schema_policy(SchemaPolicy::ExternalReadOnly)
        .build();
    let error = schema::try_schema_builder(schema::RootSetDatabases {
        archive: unlabelled,
        live: live.clone(),
    })
    .err()
    .expect("missing label refused");
    assert_eq!(
        error,
        RootSetCompositionError::SourceLabelMissing {
            set: "archive",
            expected: "archive",
        }
    );

    // Both handles swapped: the archive set is refused the live handle.
    let error = schema::try_schema_builder(schema::RootSetDatabases {
        archive: live.clone(),
        live: archive.clone(),
    })
    .err()
    .expect("swapped handles refused");
    assert_eq!(
        error,
        RootSetCompositionError::DatabasePolicyMismatch {
            set: "archive",
            expected: SchemaPolicy::ExternalReadOnly,
            actual: SchemaPolicy::Managed,
        }
    );

    // A handle of the right policy labelled for the other source.
    let error = schema::try_schema_builder(schema::RootSetDatabases {
        archive: archive.clone(),
        live: live.clone().with_source_label("archive"),
    })
    .err()
    .expect("swapped label refused");
    assert_eq!(
        error,
        RootSetCompositionError::SourceLabelMismatch {
            set: "live",
            expected: "live",
            actual: "archive".to_owned(),
        }
    );

    // The same handle cannot serve both sets.
    let error = schema::try_schema_builder(schema::RootSetDatabases {
        archive: archive.clone(),
        live: archive.clone().with_schema_policy(SchemaPolicy::Managed),
    })
    .err()
    .expect("aliased handle refused");
    assert_eq!(
        error,
        RootSetCompositionError::SourceLabelMismatch {
            set: "live",
            expected: "live",
            actual: "archive".to_owned(),
        }
    );

    // A schema policy other than the set's is refused even when labelled.
    let error = schema::try_schema_builder(schema::RootSetDatabases {
        archive: archive.clone(),
        live: live
            .clone()
            .with_schema_policy(SchemaPolicy::ExternalWritable),
    })
    .err()
    .expect("policy mismatch refused");
    assert_eq!(
        error,
        RootSetCompositionError::DatabasePolicyMismatch {
            set: "live",
            expected: SchemaPolicy::Managed,
            actual: SchemaPolicy::ExternalWritable,
        }
    );

    let descriptors = schema::GRAPHQL_ORM_ROOT_SETS;
    assert_eq!(descriptors[0].source_label, Some("archive"));
    assert_eq!(descriptors[1].source_label, Some("live"));
}

#[tokio::test]
async fn an_unbound_entity_never_falls_back_to_a_backend_typed_handle() {
    let sources = sources().await;
    let live = live_db(&sources).await;
    // Hand-built: the backend is marked multi-source, a bare handle is present,
    // but no entity is bound to a root set.
    let schema: schema::AppSchema = Schema::build(
        schema::QueryRoot::default(),
        Default::default(),
        Default::default(),
    )
    .data(live.clone())
    .data(graphql_orm::db::MultiSourceBackend::<SqliteBackend>::__generated())
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .finish();
    for query in [
        "{ archivedNotes { edges { node { id } } } }",
        "{ liveNotes { edges { node { id } } } }",
        "{ liveNote(id: \"l1\") { id } }",
    ] {
        let response = schema.execute(request(query)).await;
        assert_eq!(
            error_code(&response).as_deref(),
            Some("INTERNAL_ERROR"),
            "{query}: {response:?}"
        );
        assert_eq!(response.data, async_graphql::Value::Null, "{query}");
    }
}

#[tokio::test]
async fn single_source_schemas_keep_the_backend_typed_handle() {
    let sources = sources().await;
    let db = Database::<SqliteBackend>::new(pool(&sources.live_path, false).await);
    let built = single::schema_builder(db.clone()).finish();
    let hand_built = Schema::build(
        single::QueryRoot::default(),
        Default::default(),
        Default::default(),
    )
    .data(db)
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .finish();
    for schema in [built, hand_built] {
        assert_eq!(
            ok_json(
                schema
                    .execute(request("{ soloNotes { edges { node { id title } } } }"))
                    .await
            ),
            serde_json::json!({ "soloNotes": { "edges": [{ "node": { "id": "l1", "title": "live one" } }] } })
        );
    }
}

/// A test-only host matcher that admits a required scope only when the
/// subject holds it with an `org.` prefix removed.
struct StrippedPrefix;

impl graphql_orm::graphql::auth::ScopeMatcher for StrippedPrefix {
    fn matches(
        &self,
        request: graphql_orm::graphql::auth::ScopeMatchRequest<'_>,
    ) -> Result<bool, graphql_orm::graphql::auth::ScopeMatchError> {
        Ok(request
            .granted_scopes()
            .iter()
            .any(|granted| Some(granted.as_str()) == request.required_scope().strip_prefix("org.")))
    }
}

/// `compose_schema_roots!` serves one scope matching: every root set's
/// handle must install the same value, which the composed schema carries.
#[tokio::test]
async fn composed_root_sets_agree_on_one_scope_matching() {
    use graphql_orm::graphql::auth::ScopeMatching;

    let sources = sources().await;
    let with = |db: Database<SqliteBackend>, scope_matching: &ScopeMatching| {
        let mut db = db;
        db.set_scope_matching(scope_matching.clone());
        db
    };
    let host = ScopeMatching::host_custom(StrippedPrefix);
    let other = ScopeMatching::host_custom(StrippedPrefix);
    for (archive, live, first_set, second_set) in [
        (ScopeMatching::exact(), host.clone(), "archive", "live"),
        (host.clone(), ScopeMatching::exact(), "archive", "live"),
        (host.clone(), other.clone(), "archive", "live"),
    ] {
        let refused = schema::try_schema_builder(schema::RootSetDatabases {
            archive: with(archive_db(&sources).await, &archive),
            live: with(live_db(&sources).await, &live),
        })
        .err()
        .expect("disagreeing scope matching must not compose");
        assert!(
            matches!(
                refused,
                RootSetCompositionError::ScopeMatchingMismatch {
                    first_set: first,
                    second_set: second,
                } if first == first_set && second == second_set
            ),
            "{refused}"
        );
    }

    let archive = with(archive_db(&sources).await, &host);
    let live = with(live_db(&sources).await, &host);
    let composed: schema::AppSchema = schema::try_schema_builder(schema::RootSetDatabases {
        archive: archive.clone(),
        live: live.clone(),
    })
    .expect("one shared matcher composes")
    .finish();
    let notes = "{ archivedNotes { edges { node { id } } } liveNotes { edges { node { id } } } }";
    assert_eq!(
        ok_json(composed.execute(request(notes)).await),
        serde_json::json!({
            "archivedNotes": {"edges": [{"node": {"id": "a1"}}]},
            "liveNotes": {"edges": [{"node": {"id": "l1"}}]},
        })
    );
    // The composed schema carries that matcher: a request that overrides it
    // is refused by each root set's handle before any SQL.
    for overriding in [ScopeMatching::exact(), other] {
        let refused = composed.execute(request(notes).data(overriding)).await;
        assert_eq!(
            error_code(&refused).as_deref(),
            Some("AUTHORIZATION_MISCONFIGURED")
        );
    }
}
