// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

#[path = "support/graphql_case.rs"]
mod graphql_case;
use graphql_case::{argument_name, field_name, resolver_name};
use graphql_orm::async_graphql::{Request, Response};
use graphql_orm::futures::{Stream, StreamExt, future::poll_fn};
use graphql_orm::graphql::orm::ReadQueryObserver;
use graphql_orm::graphql::subscriptions::SubscriptionEvent;
use graphql_orm::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use tokio::time::{Duration, timeout};

type Witness<E> = SubscriptionEvent<E, SqliteBackend>;

// ============================================================================
// Synthetic generic entities: writable source records + read-only companions
// ============================================================================

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_folders",
    plural = "FolderRecords",
    default_sort = "id ASC",
    changed_companions = ["FolderView"]
)]
struct FolderRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    owner: String,
    title: String,
    /// Unmapped source-only internal column (must never leak into FolderView).
    internal_note: String,
    /// Unmapped source-only timestamp column for heartbeat filtering tests.
    heartbeat_at: i64,
}

/// Identical to `FolderRecord` except without `changed_companions`, in its own
/// module so its generated bulk-result names do not collide, used to assert
/// that `changed_companions` is codegen-only and never alters runtime
/// `EntityMetadata` or migration fingerprints.
mod baseline {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        table = "companion_folders",
        plural = "FolderRecords",
        default_sort = "id ASC"
    )]
    pub(super) struct FolderRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub(super) id: String,
        pub(super) owner: String,
        pub(super) title: String,
        pub(super) internal_note: String,
        pub(super) heartbeat_at: i64,
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_folders",
    plural = "FolderViews",
    default_sort = "id ASC",
    schema_policy = "external_read_only",
    read_policy = "companion.folder.read",
    mutations = false,
    subscriptions = true,
    changed_source = "companion"
)]
struct FolderView {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[graphql_orm(private)]
    owner: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_items",
    plural = "ItemRecords",
    default_sort = "id ASC",
    changed_companions = [ItemView, MixedChild]
)]
struct ItemRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    // Only the source quotes the FK. ItemView's relation uses the bare name.
    #[graphql_orm(db_column = "\"folder_id\"")]
    folder_id: Option<String>,
    owner: String,
    label: String,
    /// Unmapped source-only column for heartbeat / no-op update filtering tests.
    heartbeat_at: i64,
    /// Unmapped source-only internal column.
    internal_payload: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_items",
    plural = "ItemViews",
    default_sort = "id ASC",
    schema_policy = "external_read_only",
    read_policy = "companion.item.read",
    mutations = false,
    subscriptions = true,
    changed_source = "companion"
)]
struct ItemView {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    folder_id: Option<String>,
    #[graphql_orm(private)]
    owner: String,
    label: String,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "FolderView",
        from = "folder_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated",
        emit_fk = false
    )]
    folder: Option<FolderView>,
}

static PROJECTED_FOLDER_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PROJECTED_ITEM_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn folder_project_count(id: &str) -> usize {
    PROJECTED_FOLDER_IDS
        .lock()
        .unwrap()
        .iter()
        .filter(|entry| entry.as_str() == id)
        .count()
}

fn item_project_count(id: &str) -> usize {
    PROJECTED_ITEM_IDS
        .lock()
        .unwrap()
        .iter()
        .filter(|entry| entry.as_str() == id)
        .count()
}

impl ChangedCompanion<FolderRecord, SqliteBackend> for FolderView {
    fn project(source: &FolderRecord) -> Self {
        PROJECTED_FOLDER_IDS.lock().unwrap().push(source.id.clone());
        Self {
            id: if source.internal_note == "bad-projector" {
                "wrong".into()
            } else {
                source.id.clone()
            },
            owner: source.owner.clone(),
            title: source.title.clone(),
        }
    }
}

impl ChangedCompanion<ItemRecord, SqliteBackend> for ItemView {
    fn project(source: &ItemRecord) -> Self {
        PROJECTED_ITEM_IDS.lock().unwrap().push(source.id.clone());
        Self {
            id: source.id.clone(),
            folder_id: source.folder_id.clone(),
            owner: source.owner.clone(),
            label: source.label.clone(),
            folder: None,
        }
    }
}

/// Separate managed entity for same-backend `compose_schema_roots!` tests.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_host_notes",
    plural = "HostNotes",
    schema_policy = "managed",
    read_policy = "companion.host.read",
    write_policy = "companion.host.write",
    default_sort = "id ASC"
)]
struct HostNote {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
}

mod single_schema {
    use super::*;
    schema_roots! {
        query_custom_ops: [],
        entities: [FolderView, ItemView],
        generated_mutations: "none",
    }
}

mod composed_schema {
    use super::*;
    compose_schema_roots! {
        require_policies: true,
        root_sets: {
            host: {
                backend: "sqlite",
                schema_policy: "managed",
                source_label: "host",
                generated_mutations: "all",
                generated_subscriptions: "none",
                entities: [HostNote],
            },
            views: {
                backend: "sqlite",
                schema_policy: "external_read_only",
                source_label: "views",
                generated_mutations: "none",
                generated_subscriptions: "all",
                entities: [FolderView, ItemView],
            },
        },
    }
}

// ============================================================================
// Test policy and observers
// ============================================================================

#[derive(Clone)]
struct CompanionTestPolicy {
    allow_transitions: Arc<AtomicBool>,
    allow_folder_entity: Arc<AtomicBool>,
    allow_item_entity: Arc<AtomicBool>,
    allow_item_rows: Arc<AtomicBool>,
}

impl Default for CompanionTestPolicy {
    fn default() -> Self {
        Self {
            allow_transitions: Arc::default(),
            allow_folder_entity: Arc::new(AtomicBool::new(true)),
            allow_item_entity: Arc::new(AtomicBool::new(true)),
            allow_item_rows: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl EntityPolicy for CompanionTestPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        entity: &'static str,
        _policy: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            match entity {
                "FolderRecord" | "ItemRecord" => Ok(true),
                "FolderView" => Ok(kind == EntityAccessKind::Read
                    && self.allow_folder_entity.load(Ordering::SeqCst)),
                "ItemView" => {
                    Ok(kind == EntityAccessKind::Read
                        && self.allow_item_entity.load(Ordering::SeqCst))
                }
                "HostNote" => Ok(true),
                _ => Ok(false),
            }
        })
    }
}

impl RowPolicy for CompanionTestPolicy {
    fn can_read_relation_transition<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: EntityAccessSurface,
        _: &'a RelationTransition,
        source: &'a (dyn std::any::Any + Send + Sync),
        former: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            assert!(source.is::<ItemView>() && former.is::<FolderView>());
            Ok(self.allow_transitions.load(Ordering::SeqCst))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        entity: &'static str,
        _policy: Option<&'static str>,
        _surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let caller = ctx
                .and_then(|c| c.data_opt::<AuthSubject>())
                .map(|subject| subject.subject());
            match entity {
                "FolderView" => {
                    let Some(folder) = row.downcast_ref::<FolderView>() else {
                        return Ok(false);
                    };
                    Ok(caller == Some(folder.owner.as_str()))
                }
                "ItemView" => {
                    if !self.allow_item_rows.load(Ordering::SeqCst) {
                        return Ok(false);
                    }
                    let Some(item) = row.downcast_ref::<ItemView>() else {
                        return Ok(false);
                    };
                    Ok(caller == Some(item.owner.as_str()))
                }
                "FolderRecord" | "ItemRecord" | "HostNote" => Ok(true),
                _ => Ok(false),
            }
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        entity: &'static str,
        _policy: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(matches!(entity, "FolderRecord" | "ItemRecord" | "HostNote")) })
    }
}

#[derive(Clone, Default)]
struct SqlReadLog {
    queries: Arc<Mutex<Vec<String>>>,
}

impl SqlReadLog {
    fn clear(&self) {
        self.queries.lock().unwrap().clear();
    }

    fn snapshot(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }
}

impl ReadQueryObserver for SqlReadLog {
    fn on_read(&self, sql: &str, _fetched_rows: usize) {
        self.queries.lock().unwrap().push(sql.to_string());
    }
}

async fn setup_db() -> (Database, CompanionTestPolicy, SqlReadLog) {
    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    sqlx::query(
        "CREATE TABLE companion_folders (
            id TEXT PRIMARY KEY NOT NULL,
            owner TEXT NOT NULL,
            title TEXT NOT NULL,
            internal_note TEXT NOT NULL,
            heartbeat_at INTEGER NOT NULL
        )",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE companion_items (
            id TEXT PRIMARY KEY NOT NULL,
            folder_id TEXT,
            owner TEXT NOT NULL,
            label TEXT NOT NULL,
            heartbeat_at INTEGER NOT NULL,
            internal_payload TEXT NOT NULL
        )",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE companion_host_notes (
            id TEXT PRIMARY KEY NOT NULL
        )",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let policy = CompanionTestPolicy::default();
    let read_log = SqlReadLog::default();
    db.set_entity_policy(policy.clone());
    db.set_row_policy(policy.clone());
    db = db.with_read_query_observer(read_log.clone());
    (db, policy, read_log)
}

async fn registered<S: Stream<Item = Response> + Unpin>(stream: &mut S) {
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        other => panic!("unexpected initial event: {other:?}"),
    })
    .await;
}

type Selection = (&'static str, &'static str, &'static [&'static str]);
const FOLDER_SUB: Selection = ("folderViewChanged", "folderView", &["id", "title"]);
const ITEM_SUB: Selection = ("itemViewChanged", "itemView", &["id", "folderId", "label"]);

fn sub_request((root, view, fields): Selection, subject: &str) -> Request {
    let names = |fields: &[&str]| {
        fields
            .iter()
            .map(|f| field_name(f))
            .collect::<Vec<_>>()
            .join(" ")
    };
    Request::new(format!(
        "subscription {{ {} {{ {} {} {{ {} }} }} }}",
        resolver_name(root),
        names(&[
            "action",
            "changeKind",
            "id",
            "sourceEntity",
            "sourceId",
            "path"
        ]),
        field_name(view),
        names(fields),
    ))
    .data(AuthSubject::new(subject))
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn direct_create_and_update_deliver_via_projection_policy_without_source_leakage() {
    let (db, _, _) = setup_db().await;
    db.enable_changed_companion::<FolderView>();
    let schema = single_schema::schema_builder(db.clone()).finish();

    // Verify SDL exposes only allowlisted projection fields and never source custody columns.
    let sdl = schema.sdl();
    assert!(sdl.contains("type FolderView {"), "{sdl}");
    assert!(!sdl.contains(field_name("internalNote")), "{sdl}");
    assert!(!sdl.contains(field_name("heartbeatAt")), "{sdl}");
    assert!(!sdl.contains(field_name("owner")), "{sdl}");

    // Subscribe to the raw observer channel to prove no raw snapshot with private fields is emitted.
    let mut raw_observer = db
        .ensure_event_sender::<FolderViewChangedEvent>()
        .subscribe();

    let mut alice = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    let mut bob = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "bob")));
    registered(&mut alice).await;
    registered(&mut bob).await;

    // Insert Alice's folder.
    FolderRecord::insert(
        &db,
        CreateFolderRecordInput {
            id: "f-alice".into(),
            owner: "alice".into(),
            title: "Alpha".into(),
            internal_note: "private-source-note".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();

    let created = timeout(Duration::from_secs(5), alice.next())
        .await
        .expect("alice receives CREATED")
        .expect("stream open");
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let json = created.data.into_json().unwrap();
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("action")],
        "CREATED"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "DIRECT"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("id")],
        "f-alice"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("sourceEntity")],
        serde_json::Value::Null
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("sourceId")],
        serde_json::Value::Null
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("path")],
        serde_json::json!([])
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("folderView")][field_name("title")],
        "Alpha"
    );

    // Bob must never see Alice's folder.
    assert!(
        timeout(Duration::from_millis(100), bob.next())
            .await
            .is_err(),
        "bob must not receive alice's direct event"
    );

    // Update mapped `title` column -> Alice receives UPDATED.
    FolderRecord::update_by_id(
        &db,
        &"f-alice".to_string(),
        UpdateFolderRecordInput {
            title: Some("Alpha v2".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let updated = timeout(Duration::from_secs(5), alice.next())
        .await
        .expect("alice receives UPDATED")
        .expect("stream open");
    assert!(updated.errors.is_empty(), "{:?}", updated.errors);
    let json = updated.data.into_json().unwrap();
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("action")],
        "UPDATED"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "DIRECT"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("folderView")][field_name("title")],
        "Alpha v2"
    );

    // Raw observer channel must remain empty (no private projection snapshot leaked).
    assert!(
        raw_observer.try_recv().is_err(),
        "companion writes must not publish raw projection observer snapshots"
    );
}

#[tokio::test]
async fn upward_propagation_uses_projection_provenance_and_delete_suppresses_direct_event() {
    let (db, _, _) = setup_db().await;
    db.enable_changed_companion::<FolderView>();
    db.enable_changed_companion::<ItemView>();
    let schema = single_schema::schema_builder(db.clone()).finish();

    FolderRecord::insert(
        &db,
        CreateFolderRecordInput {
            id: "f1".into(),
            owner: "alice".into(),
            title: "Docs".into(),
            internal_note: "n".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();

    let mut folder_sub = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    let mut item_sub = Box::pin(schema.execute_stream(sub_request(ITEM_SUB, "alice")));
    registered(&mut folder_sub).await;
    registered(&mut item_sub).await;

    // Raw observer on parent companion must also stay empty during upward propagation.
    let mut raw_parent_observer = db
        .ensure_event_sender::<FolderViewChangedEvent>()
        .subscribe();

    // Child Created -> direct ItemViewChanged + propagated FolderViewChanged with projection provenance.
    ItemRecord::insert(
        &db,
        CreateItemRecordInput {
            id: "i1".into(),
            folder_id: Some("f1".into()),
            owner: "alice".into(),
            label: "First".into(),
            heartbeat_at: 10,
            internal_payload: "secret".into(),
        },
    )
    .await
    .unwrap();

    let item_evt = timeout(Duration::from_secs(5), item_sub.next())
        .await
        .expect("item CREATED")
        .unwrap();
    assert!(item_evt.errors.is_empty(), "{:?}", item_evt.errors);
    let item_json = item_evt.data.into_json().unwrap();
    assert_eq!(
        item_json[resolver_name("itemViewChanged")][field_name("action")],
        "CREATED"
    );
    assert_eq!(
        item_json[resolver_name("itemViewChanged")][field_name("changeKind")],
        "DIRECT"
    );
    assert_eq!(
        item_json[resolver_name("itemViewChanged")][field_name("itemView")][field_name("label")],
        "First"
    );

    let parent_evt = timeout(Duration::from_secs(5), folder_sub.next())
        .await
        .expect("parent PROPAGATED on child create")
        .unwrap();
    assert!(parent_evt.errors.is_empty(), "{:?}", parent_evt.errors);
    let parent_json = parent_evt.data.into_json().unwrap();
    assert_eq!(
        parent_json[resolver_name("folderViewChanged")][field_name("action")],
        "UPDATED"
    );
    assert_eq!(
        parent_json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "PROPAGATED"
    );
    assert_eq!(
        parent_json[resolver_name("folderViewChanged")][field_name("id")],
        "f1"
    );
    assert_eq!(
        parent_json[resolver_name("folderViewChanged")][field_name("sourceEntity")],
        "ItemView"
    );
    assert_eq!(
        parent_json[resolver_name("folderViewChanged")][field_name("sourceId")],
        "i1"
    );
    assert_eq!(
        parent_json[resolver_name("folderViewChanged")][field_name("path")],
        serde_json::json!([field_name("folder")])
    );

    // Child Updated -> direct ItemViewChanged + propagated FolderViewChanged with projection provenance.
    ItemRecord::update_by_id(
        &db,
        &"i1".to_string(),
        UpdateItemRecordInput {
            label: Some("Second".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let item_upd = timeout(Duration::from_secs(5), item_sub.next())
        .await
        .expect("item UPDATED")
        .unwrap();
    assert_eq!(
        item_upd.data.into_json().unwrap()[resolver_name("itemViewChanged")]
            [field_name("itemView")][field_name("label")],
        "Second"
    );

    let parent_upd = timeout(Duration::from_secs(5), folder_sub.next())
        .await
        .expect("parent PROPAGATED on child update")
        .unwrap();
    let parent_upd_json = parent_upd.data.into_json().unwrap();
    assert_eq!(
        parent_upd_json[resolver_name("folderViewChanged")][field_name("action")],
        "UPDATED"
    );
    assert_eq!(
        parent_upd_json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "PROPAGATED"
    );
    assert_eq!(
        parent_upd_json[resolver_name("folderViewChanged")][field_name("sourceEntity")],
        "ItemView"
    );
    assert_eq!(
        parent_upd_json[resolver_name("folderViewChanged")][field_name("sourceId")],
        "i1"
    );

    // Child hard Deleted -> suppresses direct ItemViewChanged, propagates delete-target Updated to parent.
    assert!(
        ItemRecord::delete_by_id(&db, &"i1".to_string())
            .await
            .unwrap()
    );

    assert!(
        timeout(Duration::from_millis(120), item_sub.next())
            .await
            .is_err(),
        "direct Deleted event on companion projection must be suppressed"
    );

    let parent_del = timeout(Duration::from_secs(5), folder_sub.next())
        .await
        .expect("parent PROPAGATED Updated on child delete")
        .unwrap();
    assert!(parent_del.errors.is_empty(), "{:?}", parent_del.errors);
    let parent_del_json = parent_del.data.into_json().unwrap();
    assert_eq!(
        parent_del_json[resolver_name("folderViewChanged")][field_name("action")],
        "UPDATED"
    );
    assert_eq!(
        parent_del_json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "PROPAGATED"
    );
    assert_eq!(
        parent_del_json[resolver_name("folderViewChanged")][field_name("id")],
        "f1"
    );
    assert_eq!(
        parent_del_json[resolver_name("folderViewChanged")][field_name("sourceEntity")],
        serde_json::Value::Null
    );
    assert_eq!(
        parent_del_json[resolver_name("folderViewChanged")][field_name("sourceId")],
        serde_json::Value::Null
    );
    assert_eq!(
        parent_del_json[resolver_name("folderViewChanged")][field_name("path")],
        serde_json::json!([field_name("folder")])
    );

    assert!(
        raw_parent_observer.try_recv().is_err(),
        "propagated companion writes must not publish raw observer snapshots"
    );
}

#[tokio::test]
async fn denied_source_row_suppresses_upward_propagation_to_parent() {
    let (db, policy, _) = setup_db().await;
    db.enable_changed_companion::<FolderView>();
    db.enable_changed_companion::<ItemView>();
    let schema = single_schema::schema_builder(db.clone()).finish();

    FolderRecord::insert(
        &db,
        CreateFolderRecordInput {
            id: "f1".into(),
            owner: "alice".into(),
            title: "Alice Folder".into(),
            internal_note: "n".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();

    let mut alice_folder = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut alice_folder).await;

    // 1) A child owned by Bob inside Alice's folder -> ItemView RowPolicy denies Alice -> no parent event.
    ItemRecord::insert(
        &db,
        CreateItemRecordInput {
            id: "i-foreign".into(),
            folder_id: Some("f1".into()),
            owner: "bob".into(),
            label: "Foreign".into(),
            heartbeat_at: 1,
            internal_payload: "p".into(),
        },
    )
    .await
    .unwrap();

    assert!(
        timeout(Duration::from_millis(120), alice_folder.next())
            .await
            .is_err(),
        "foreign child row must not propagate to Alice's folder subscription"
    );

    // 2) Policy dynamically denies ItemView row reads -> Alice's own item also cannot propagate.
    policy.allow_item_rows.store(false, Ordering::SeqCst);
    ItemRecord::insert(
        &db,
        CreateItemRecordInput {
            id: "i-denied".into(),
            folder_id: Some("f1".into()),
            owner: "alice".into(),
            label: "Denied".into(),
            heartbeat_at: 2,
            internal_payload: "p".into(),
        },
    )
    .await
    .unwrap();

    assert!(
        timeout(Duration::from_millis(120), alice_folder.next())
            .await
            .is_err(),
        "denied child projection row must suppress upward propagation"
    );
}

#[tokio::test]
async fn unmapped_column_update_emits_zero_events_and_zero_propagation_selects() {
    let (db, _, read_log) = setup_db().await;
    db.enable_changed_companion::<FolderView>();
    db.enable_changed_companion::<ItemView>();
    let schema = single_schema::schema_builder(db.clone()).finish();

    FolderRecord::insert(
        &db,
        CreateFolderRecordInput {
            id: "f-unmapped".into(),
            owner: "alice".into(),
            title: "Docs".into(),
            internal_note: "n".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();
    ItemRecord::insert(
        &db,
        CreateItemRecordInput {
            id: "i-unmapped".into(),
            folder_id: Some("f-unmapped".into()),
            owner: "alice".into(),
            label: "One".into(),
            heartbeat_at: 1,
            internal_payload: "p".into(),
        },
    )
    .await
    .unwrap();

    let mut folder_sub = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    let mut item_sub = Box::pin(schema.execute_stream(sub_request(ITEM_SUB, "alice")));
    registered(&mut folder_sub).await;
    registered(&mut item_sub).await;

    read_log.clear();
    let project_before = item_project_count("i-unmapped");

    // Update ONLY unmapped columns (`heartbeat_at`, `internal_payload`).
    ItemRecord::update_by_id(
        &db,
        &"i-unmapped".to_string(),
        UpdateItemRecordInput {
            heartbeat_at: Some(99),
            internal_payload: Some("p2".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        item_project_count("i-unmapped"),
        project_before,
        "unmapped column update must skip projection entirely"
    );
    let reads = read_log.snapshot();
    assert!(
        reads.iter().all(|sql| !sql.contains("companion_folders")),
        "unmapped column update must execute 0 propagation SELECTs against parent table, got: {reads:?}"
    );
    assert!(
        timeout(Duration::from_millis(120), item_sub.next())
            .await
            .is_err(),
        "unmapped column update must emit 0 direct companion events"
    );
    assert!(
        timeout(Duration::from_millis(120), folder_sub.next())
            .await
            .is_err(),
        "unmapped column update must emit 0 propagated companion events"
    );
}

#[tokio::test]
async fn transaction_rollback_drops_queued_companion_witnesses() {
    let (db, _, _) = setup_db().await;
    db.enable_changed_companion::<FolderView>();
    db.enable_changed_companion::<ItemView>();
    let schema = single_schema::schema_builder(db.clone()).finish();

    let mut folder_sub = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut folder_sub).await;

    let outcome = db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                FolderRecord::insert_in_mutation_context(
                    tx,
                    CreateFolderRecordInput {
                        id: "f-rollback".into(),
                        owner: "alice".into(),
                        title: "Rolled Back".into(),
                        internal_note: "n".into(),
                        heartbeat_at: 1,
                    },
                )
                .await
                .map_err(|err| OrmPublicError::internal(err.to_string()))?;
                Err::<(), _>(OrmPublicError::internal("intentional rollback"))
            })
        })
        .await;
    assert!(outcome.is_err());

    assert!(
        timeout(Duration::from_millis(120), folder_sub.next())
            .await
            .is_err(),
        "rolled-back transaction must deliver 0 companion events"
    );
}

#[tokio::test]
async fn disabled_by_default_emits_zero_events_and_zero_propagation_selects() {
    let (db, _, read_log) = setup_db().await;
    // Deliberately do NOT call `db.enable_changed_companion::<...>()`!
    let schema = single_schema::schema_builder(db.clone()).finish();

    let mut folder_sub = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    let mut item_sub = Box::pin(schema.execute_stream(sub_request(ITEM_SUB, "alice")));
    registered(&mut folder_sub).await;
    registered(&mut item_sub).await;

    let folder_before = folder_project_count("f-disabled");
    let item_before = item_project_count("i-disabled");
    read_log.clear();

    FolderRecord::insert(
        &db,
        CreateFolderRecordInput {
            id: "f-disabled".into(),
            owner: "alice".into(),
            title: "Quiet".into(),
            internal_note: "n".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();
    ItemRecord::insert(
        &db,
        CreateItemRecordInput {
            id: "i-disabled".into(),
            folder_id: Some("f-disabled".into()),
            owner: "alice".into(),
            label: "Quiet Item".into(),
            heartbeat_at: 1,
            internal_payload: "p".into(),
        },
    )
    .await
    .unwrap();

    assert_eq!(folder_project_count("f-disabled"), folder_before);
    assert_eq!(item_project_count("i-disabled"), item_before);
    let reads = read_log.snapshot();
    assert!(
        reads.iter().all(|sql| !sql.contains("companion_folders")),
        "disabled companion must execute 0 propagation SELECTs, got: {reads:?}"
    );
    assert!(
        timeout(Duration::from_millis(120), folder_sub.next())
            .await
            .is_err(),
        "disabled companion must emit 0 folder events"
    );
    assert!(
        timeout(Duration::from_millis(120), item_sub.next())
            .await
            .is_err(),
        "disabled companion must emit 0 item events"
    );
}

#[tokio::test]
async fn raw_observer_event_forgery_cannot_enter_generated_delivery() {
    let (db, _, _) = setup_db().await;
    db.enable_changed_companion::<FolderView>();
    let schema = single_schema::schema_builder(db.clone()).finish();

    FolderRecord::insert(
        &db,
        CreateFolderRecordInput {
            id: "f-real".into(),
            owner: "alice".into(),
            title: "Real".into(),
            internal_note: "n".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();

    let mut folder_sub = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut folder_sub).await;

    // Emit a raw forged event directly onto the observer channel.
    db.emit_event(FolderViewChangedEvent {
        action: ChangeAction::Updated,
        change_kind: ChangeKind::Direct,
        id: "f-real".into(),
        source_entity: None,
        source_id: None,
        path: Vec::new(),
        entity: Some(FolderView {
            id: "f-real".into(),
            owner: "alice".into(),
            title: "Forged".into(),
        }),
    });

    assert!(
        timeout(Duration::from_millis(120), folder_sub.next())
            .await
            .is_err(),
        "raw db.emit_event forgery must never enter generated Changed delivery"
    );
}

#[tokio::test]
async fn composed_same_backend_readonly_companion_set_delivers_through_composed_handle() {
    let (db, _, _) = setup_db().await;

    // Two derived handles sharing one EventSenders bus: writable `host` + read-only `views`.
    let host = db.clone().with_source_label("host");
    let views = db
        .clone()
        .with_schema_policy(SchemaPolicy::ExternalReadOnly)
        .with_source_label("views");

    // Enable companions on the derived read-only handle: must be visible to the host handle too!
    views.enable_changed_companion::<FolderView>();
    views.enable_changed_companion::<ItemView>();

    let schema = composed_schema::try_schema_builder(composed_schema::RootSetDatabases {
        host: host.clone(),
        views,
    })
    .expect("composed companion schema builds cleanly")
    .finish();

    let sdl = schema.sdl();
    assert!(sdl.contains(resolver_name("folderViewChanged")), "{sdl}");
    assert!(sdl.contains(resolver_name("itemViewChanged")), "{sdl}");
    assert!(!sdl.contains(resolver_name("createFolderView")), "{sdl}");

    let mut folder_sub = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut folder_sub).await;

    // Write via the `host` handle -> witness flows through shared EventSenders to `views` handle.
    FolderRecord::insert(
        &host,
        CreateFolderRecordInput {
            id: "f-composed".into(),
            owner: "alice".into(),
            title: "Composed".into(),
            internal_note: "n".into(),
            heartbeat_at: 1,
        },
    )
    .await
    .unwrap();

    let created = timeout(Duration::from_secs(5), folder_sub.next())
        .await
        .expect("composed companion stream receives CREATED")
        .unwrap();
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let json = created.data.into_json().unwrap();
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("id")],
        "f-composed"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "DIRECT"
    );
    assert_eq!(
        json[resolver_name("folderViewChanged")][field_name("folderView")][field_name("title")],
        "Composed"
    );

    // Child write via `host` propagates up to parent on the composed `views` stream.
    ItemRecord::insert(
        &host,
        CreateItemRecordInput {
            id: "i-composed".into(),
            folder_id: Some("f-composed".into()),
            owner: "alice".into(),
            label: "Child".into(),
            heartbeat_at: 1,
            internal_payload: "p".into(),
        },
    )
    .await
    .unwrap();

    let propagated = timeout(Duration::from_secs(5), folder_sub.next())
        .await
        .expect("composed companion stream receives PROPAGATED")
        .unwrap();
    assert!(propagated.errors.is_empty(), "{:?}", propagated.errors);
    let prop_json = propagated.data.into_json().unwrap();
    assert_eq!(
        prop_json[resolver_name("folderViewChanged")][field_name("action")],
        "UPDATED"
    );
    assert_eq!(
        prop_json[resolver_name("folderViewChanged")][field_name("changeKind")],
        "PROPAGATED"
    );
    assert_eq!(
        prop_json[resolver_name("folderViewChanged")][field_name("sourceEntity")],
        "ItemView"
    );
    assert_eq!(
        prop_json[resolver_name("folderViewChanged")][field_name("sourceId")],
        "i-composed"
    );
}

#[test]
fn changed_companions_does_not_alter_entity_metadata_or_migration_fingerprint() {
    let with_companion = FolderRecord::metadata();
    let baseline = baseline::FolderRecord::metadata();

    assert_eq!(with_companion.table_name, baseline.table_name);
    assert_eq!(with_companion.primary_keys, baseline.primary_keys);
    assert_eq!(with_companion.fields.len(), baseline.fields.len());
    for (left, right) in with_companion.fields.iter().zip(baseline.fields.iter()) {
        assert_eq!(left.name, right.name);
        assert_eq!(left.sql_type, right.sql_type);
        assert_eq!(left.nullable, right.nullable);
    }

    let snapshot_with =
        schema_snapshot_from_entities(DatabaseBackend::Sqlite, "v1", &[with_companion]);
    let snapshot_baseline =
        schema_snapshot_from_entities(DatabaseBackend::Sqlite, "v1", &[baseline]);
    assert_eq!(
        serde_json::to_value(&snapshot_with).unwrap(),
        serde_json::to_value(&snapshot_baseline).unwrap(),
        "adding changed_companions must not alter schema snapshot / migration fingerprint"
    );

    let target_with = SchemaTarget::from_entities(
        &[with_companion],
        &[<FolderRecord as DatabaseRls>::rls_metadata()],
    );
    let target_baseline = SchemaTarget::from_entities(
        &[baseline],
        &[<baseline::FolderRecord as DatabaseRls>::rls_metadata()],
    );
    assert_eq!(
        format!("{target_with:?}"),
        format!("{target_baseline:?}"),
        "adding changed_companions must not alter SchemaTarget"
    );
}

async fn seeded() -> (Database, CompanionTestPolicy) {
    let (db, policy, _) = setup_db().await;
    sqlx::query("INSERT INTO companion_folders VALUES ('A','alice','A','',0),('B','alice','B','',0),('C','alice','C','',0)")
        .execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO companion_items VALUES ('child','A','alice','original',0,'')")
        .execute(db.pool())
        .await
        .unwrap();
    db.enable_changed_companion::<ItemView>();
    db.enable_changed_companion::<FolderView>();
    (db, policy)
}

async fn failed_write(delete: bool, fail_commit: bool) {
    let (db, _) = seeded().await;
    sqlx::query("CREATE TABLE commit_guard (item TEXT REFERENCES companion_items(id) DEFERRABLE INITIALLY DEFERRED)")
        .execute(db.pool()).await.unwrap();
    let schema = single_schema::schema_builder(db.clone()).finish();
    let mut stream = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut stream).await;
    let mut child = db
        .ensure_event_sender::<Witness<ItemViewChangedEvent>>()
        .subscribe();
    let mut parent = db
        .ensure_event_sender::<Witness<FolderViewChangedEvent>>()
        .subscribe();
    let outcome = db
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let id = "child".to_string();
                if delete {
                    assert!(tx.delete_by_id::<ItemRecord>(&id).await.unwrap());
                } else {
                    tx.update_by_id::<ItemRecord>(
                        &id,
                        UpdateItemRecordInput {
                            label: Some("uncommitted".into()),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                }
                tx.emit_queued_events();
                if fail_commit {
                    sqlx::query("INSERT INTO commit_guard VALUES ('missing')")
                        .execute(tx.executor().unwrap())
                        .await
                        .unwrap();
                    Ok(())
                } else {
                    Err(OrmPublicError::internal("rollback"))
                }
            })
        })
        .await;
    assert!(outcome.is_err());
    let frame = timeout(Duration::from_millis(120), stream.next()).await;
    assert_eq!(
        (
            child.try_recv().is_ok(),
            parent.try_recv().is_ok(),
            frame.is_ok()
        ),
        (false, false, false)
    );
}

#[tokio::test]
async fn explicit_drain_before_rollback() {
    failed_write(false, false).await;
}

#[tokio::test]
async fn explicit_drain_before_failed_commit() {
    failed_write(false, true).await;
}

#[tokio::test]
async fn explicit_drain_before_delete_rollback() {
    failed_write(true, false).await;
}

async fn assert_moved_parents(destinations: &[Option<&str>], allow: bool, expected: &[&str]) {
    let (db, policy) = seeded().await;
    policy.allow_transitions.store(allow, Ordering::SeqCst);
    let schema = single_schema::schema_builder(db.clone()).finish();
    let mut stream = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut stream).await;
    let moves: Vec<_> = destinations
        .iter()
        .map(|id| id.map(str::to_owned))
        .collect();
    db.transaction(TransactionMode::Default, move |tx| {
        Box::pin(async move {
            for folder_id in moves {
                tx.update_by_id::<ItemRecord>(
                    &"child".into(),
                    UpdateItemRecordInput {
                        folder_id: Some(folder_id),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            }
            Ok(())
        })
    })
    .await
    .unwrap();
    assert_released_parents(&mut stream, expected).await;
}

/// Expected frames get a long deadline, because a busy machine can deliver them
/// late. Only the check that no further frame follows uses a short wait.
async fn assert_released_parents<S: Stream<Item = Response> + Unpin>(
    stream: &mut S,
    expected: &[&str],
) {
    let mut ids = Vec::new();
    loop {
        let wait = if ids.len() < expected.len() {
            Duration::from_secs(10)
        } else {
            Duration::from_millis(150)
        };
        let Ok(Some(frame)) = timeout(wait, stream.next()).await else {
            break;
        };
        assert!(frame.errors.is_empty(), "{:?}", frame.errors);
        ids.push(
            frame.data.into_json().unwrap()[resolver_name("folderViewChanged")][field_name("id")]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    ids.sort();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn authorized_move_invalidates_both_parents() {
    assert_moved_parents(&[Some("B")], true, &["A", "B"]).await;
}

#[tokio::test]
async fn authorized_detach_invalidates_former_parent() {
    assert_moved_parents(&[None], true, &["A"]).await;
}

#[tokio::test]
async fn denied_move_only_invalidates_current_parent() {
    assert_moved_parents(&[Some("B")], false, &["B"]).await;
}

#[tokio::test]
async fn intermediate_move_is_superseded() {
    assert_moved_parents(&[Some("B"), Some("C")], true, &["A", "C"]).await;
}

struct MoveAgain(AtomicBool);

impl MutationHook for MoveAgain {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.entity_name == "ItemRecord"
                && event.phase == MutationPhase::After
                && self.0.swap(false, Ordering::SeqCst)
            {
                tx.update_by_id::<ItemRecord>(
                    &event.id,
                    UpdateItemRecordInput {
                        folder_id: Some(Some("C".into())),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn after_hook_move_keeps_the_original_parent() {
    let (mut db, policy) = seeded().await;
    policy.allow_transitions.store(true, Ordering::SeqCst);
    db.set_mutation_hook(MoveAgain(AtomicBool::new(true)));
    let schema = single_schema::schema_builder(db.clone()).finish();
    let mut stream = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut stream).await;
    ItemRecord::update_by_id(
        &db,
        &"child".into(),
        UpdateItemRecordInput {
            folder_id: Some(Some("B".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_released_parents(&mut stream, &["A", "C"]).await;
}

#[tokio::test]
async fn created_and_deleted_children_have_no_former_parent() {
    let (db, policy) = seeded().await;
    policy.allow_transitions.store(true, Ordering::SeqCst);
    let schema = single_schema::schema_builder(db.clone()).finish();
    let mut stream = Box::pin(schema.execute_stream(sub_request(FOLDER_SUB, "alice")));
    registered(&mut stream).await;
    let mut parents = db
        .ensure_event_sender::<Witness<FolderViewChangedEvent>>()
        .subscribe();
    db.transaction(TransactionMode::Default, |tx| {
        Box::pin(async move {
            tx.insert::<ItemRecord>(CreateItemRecordInput {
                id: "new".into(),
                folder_id: Some("A".into()),
                owner: "alice".into(),
                label: "new".into(),
                heartbeat_at: 0,
                internal_payload: String::new(),
            })
            .await
            .unwrap();
            for (child, destination) in [("new", "B"), ("child", "C")] {
                tx.update_by_id::<ItemRecord>(
                    &child.to_owned(),
                    UpdateItemRecordInput {
                        folder_id: Some(Some(destination.into())),
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();
            }
            assert!(
                tx.delete_by_id::<ItemRecord>(&"child".into())
                    .await
                    .unwrap()
            );
            Ok(())
        })
    })
    .await
    .unwrap();
    // Only the initial current-edge witness of the new row targets A. No
    // transition from A should even be published for either child.
    let mut initial = 0;
    while let Ok(witness) = parents.try_recv() {
        if witness.event.id == "A" {
            initial += 1;
            assert_eq!(witness.event.source_id.as_deref(), Some("new"));
        }
    }
    assert_eq!(initial, 1);
    assert_released_parents(&mut stream, &["B", "C"]).await;
}

#[tokio::test]
async fn changed_projection_key_errors_and_rolls_back() {
    let (db, _) = seeded().await;
    let mut witness = db
        .ensure_event_sender::<Witness<FolderViewChangedEvent>>()
        .subscribe();
    let err = FolderRecord::update_by_id(
        &db,
        &"A".into(),
        UpdateFolderRecordInput {
            internal_note: Some("bad-projector".into()),
            title: Some("bad".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("primary-key"), "{err}");
    assert!(witness.try_recv().is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT title FROM companion_folders WHERE id='A'")
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "A"
    );
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_items",
    plural = "MixedChildren",
    schema_policy = "external_read_only",
    subscriptions = true,
    changed_source = "companion"
)]
struct MixedChild {
    #[primary_key]
    #[sortable]
    id: String,
    folder_id: Option<String>,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "MixedParent",
        from = "folder_id",
        to = "id",
        propagate_change = "up",
        emit_fk = false
    )]
    parent: Option<MixedParent>,
}

impl ChangedCompanion<ItemRecord, SqliteBackend> for MixedChild {
    fn project(source: &ItemRecord) -> Self {
        Self {
            id: source.id.clone(),
            folder_id: source.folder_id.clone(),
            parent: None,
        }
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_folders",
    plural = "MixedParents",
    schema_policy = "external_read_only",
    subscriptions = true
)]
struct MixedParent {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(private)]
    owner: String,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "MixedAncestor",
        from = "id",
        to = "id",
        propagate_change = "up",
        emit_fk = false
    )]
    ancestor: Option<MixedAncestor>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "companion_folders",
    plural = "MixedAncestors",
    schema_policy = "external_read_only",
    subscriptions = true
)]
struct MixedAncestor {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(private)]
    owner: String,
}

#[tokio::test]
async fn mixed_edges_suppress_raw_snapshots_at_every_hop() {
    let (db, _) = seeded().await;
    db.enable_changed_companion::<MixedChild>();
    let mut source = db
        .ensure_event_sender::<ItemRecordChangedEvent>()
        .subscribe();
    let mut parent = db
        .ensure_event_sender::<MixedParentChangedEvent>()
        .subscribe();
    let mut ancestor = db
        .ensure_event_sender::<MixedAncestorChangedEvent>()
        .subscribe();
    let mut parent_witness = db
        .ensure_event_sender::<Witness<MixedParentChangedEvent>>()
        .subscribe();
    let mut ancestor_witness = db
        .ensure_event_sender::<Witness<MixedAncestorChangedEvent>>()
        .subscribe();
    ItemRecord::insert(
        &db,
        CreateItemRecordInput {
            id: "bob-item".into(),
            folder_id: Some("A".into()),
            owner: "bob".into(),
            label: "bob".into(),
            heartbeat_at: 0,
            internal_payload: "secret".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(source.try_recv().unwrap().entity.unwrap().owner, "bob");
    assert!(parent_witness.try_recv().is_ok() && ancestor_witness.try_recv().is_ok());
    assert_eq!(
        (parent.try_recv().is_ok(), ancestor.try_recv().is_ok()),
        (false, false)
    );
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "clocked",
    plural = "ClockedRows",
    upsert = "reference",
    auth = "none",
    changed_companions = [VersionView, ClockView]
)]
struct ClockedRow {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    reference: String,
    status: String,
    #[graphql_orm(version = "managed", default = "0")]
    revision: i64,
    #[graphql_orm(default = "0")]
    updated_at: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "clocked",
    plural = "VersionViews",
    schema_policy = "external_read_only",
    subscriptions = true,
    changed_source = "companion"
)]
struct VersionView {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(db_column = "\"revision\"")]
    revision: i64,
}

impl ChangedCompanion<ClockedRow, SqliteBackend> for VersionView {
    fn project(source: &ClockedRow) -> Self {
        Self {
            id: source.id.clone(),
            revision: source.revision,
        }
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "clocked",
    plural = "ClockViews",
    schema_policy = "external_read_only",
    subscriptions = true,
    changed_source = "companion"
)]
struct ClockView {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(db_column = "\"updated_at\"")]
    updated_at: i64,
}

impl ChangedCompanion<ClockedRow, SqliteBackend> for ClockView {
    fn project(source: &ClockedRow) -> Self {
        Self {
            id: source.id.clone(),
            updated_at: source.updated_at,
        }
    }
}

mod clocked_schema {
    use super::*;
    schema_roots! { query_custom_ops: [], entities: [ClockedRow], }
}

#[tokio::test]
async fn automatic_sql_assignments_notify_each_mapped_projection() {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    sqlx::query("CREATE TABLE clocked (id TEXT PRIMARY KEY, reference TEXT UNIQUE, status TEXT, revision INTEGER DEFAULT 0, updated_at INTEGER DEFAULT 0)").execute(db.pool()).await.unwrap();
    sqlx::query("INSERT INTO clocked VALUES ('k','ref','start',0,0)")
        .execute(db.pool())
        .await
        .unwrap();
    db.enable_changed_companion::<VersionView>();
    db.enable_changed_companion::<ClockView>();
    let mut version = db
        .ensure_event_sender::<Witness<VersionViewChangedEvent>>()
        .subscribe();
    let mut clock = db
        .ensure_event_sender::<Witness<ClockViewChangedEvent>>()
        .subscribe();
    let id = "k".to_owned();
    let schema = clocked_schema::schema_builder(db.clone()).finish();
    let modes = [
        "single",
        "bulk",
        "upsert",
        "cas",
        "graphql",
        "graphqlBulk",
        "graphqlUpsert",
    ];
    let mut missing = Vec::new();
    for (index, mode) in modes.into_iter().enumerate() {
        sqlx::query("UPDATE clocked SET updated_at=0")
            .execute(db.pool())
            .await
            .unwrap();
        let input = UpdateClockedRowInput {
            status: Some(mode.into()),
            ..Default::default()
        };
        match mode {
            "single" => {
                ClockedRow::update_by_id(&db, &id, input).await.unwrap();
            }
            "bulk" => {
                ClockedRow::update_where(
                    &db,
                    ClockedRowWhereInput {
                        id: Some(StringFilter {
                            eq: Some(id.clone()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    input,
                )
                .await
                .unwrap();
            }
            "upsert" => {
                ClockedRow::upsert(
                    &db,
                    CreateClockedRowInput {
                        id: id.clone(),
                        reference: "ref".into(),
                        status: mode.into(),
                    },
                )
                .await
                .unwrap();
            }
            "cas" => {
                ClockedRow::compare_and_swap(&db, &id, 3, ClockedRowWhereInput::default(), input)
                    .await
                    .unwrap();
            }
            _ => {
                let id_arg = argument_name("id");
                let id = field_name("id");
                let reference = field_name("reference");
                let status = field_name("status");
                let input = argument_name("input");
                let where_arg = argument_name("where");
                let eq = field_name("eq");
                let (root, args) = match mode {
                    "graphql" => (
                        "updateClockedRow",
                        format!(r#"{id_arg}: "k", {input}: {{ {status}: "{mode}" }}"#),
                    ),
                    "graphqlBulk" => (
                        "updateClockedRows",
                        format!(
                            r#"{where_arg}: {{ {id}: {{ {eq}: "k" }} }}, {input}: {{ {status}: "{mode}" }}"#
                        ),
                    ),
                    _ => (
                        "upsertClockedRow",
                        format!(
                            r#"{input}: {{ {id}: "k", {reference}: "ref", {status}: "{mode}" }}"#
                        ),
                    ),
                };
                let response = schema
                    .execute(format!(
                        "mutation {{ {}({args}) {{ __typename }} }}",
                        resolver_name(root)
                    ))
                    .await;
                assert!(response.errors.is_empty(), "{response:?}");
            }
        }
        let (revision, time, status) = sqlx::query_as::<_, (i64, i64, String)>(
            "SELECT revision, updated_at, status FROM clocked",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(revision, index as i64 + 1);
        assert!(time > 0);
        assert_eq!(status, mode);
        if version.try_recv().is_err() {
            missing.push((mode, "version"));
        }
        if clock.try_recv().is_err() {
            missing.push((mode, "clock"));
        }
        assert!(version.try_recv().is_err() && clock.try_recv().is_err());
    }
    assert!(missing.is_empty(), "missing witnesses: {missing:?}");
}
