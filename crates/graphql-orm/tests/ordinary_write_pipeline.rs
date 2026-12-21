//! Ordinary generated single-row writes must roll back when their After
//! hook refuses or GraphQL execution is cancelled before commit begins.
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres")))
))]

#[cfg(feature = "_mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::async_graphql::ErrorExtensions;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Payload {
    label: String,
    #[serde(skip)]
    input_lease: Option<Arc<InputLease>>,
}

#[derive(Debug)]
struct InputLease(Arc<AtomicBool>);

impl Drop for InputLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(
        table = "ordinary_write_records",
        plural = "OrdinaryWriteRecords",
        auth = "required",
        notify_with = "notify_write",
        mutation_error_codes,
        write_policy = "ordinary.write",
        mutation_shapes = "create,delete,update"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "ordinary_write_records",
        plural = "OrdinaryWriteRecords",
        auth = "required",
        notify_with = "notify_write",
        mutation_error_codes,
        write_policy = "ordinary.write",
        mutation_shapes = "create,delete,update"
    )
)]
#[graphql_orm(operation_authorization(categories = ["create"], all_scopes = ["records.create"]))]
struct OrdinaryWriteRecord {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[graphql_orm(write_policy = "ordinary.label")]
    label: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    payload: Option<Payload>,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

#[cfg(not(feature = "_mssql"))]
schema_roots! { query_custom_ops: [], entities: [OrdinaryWriteRecord] }
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [OrdinaryWriteRecord],
    query_custom_ops: [],
    entities: [OrdinaryWriteRecord],
}

const TARGET: &str = "SELECT id, label, version FROM ordinary_write_records WHERE id = 'target'";
const CREATED: &str = "SELECT id, label, version FROM ordinary_write_records WHERE id = 'created'";
const TIMEOUT: Duration = Duration::from_secs(10);
const CREATE_MUTATION: &str = r#"mutation {
    createOrdinaryWriteRecord(input: { id: "created", label: "original", payload: { label: "payload" } }) {
        success error errorCode ordinaryWriteRecord { label }
    }
}"#;

fn create_subject() -> AuthSubject {
    AuthSubject::builder("create-test")
        .scopes(vec!["records.create".to_owned()])
        .build()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Commit,
    RefuseAssurance,
    RefuseEntity,
    RefuseTransform,
    RefuseField,
    RefuseBefore,
    RefuseAfter,
    RefuseWrittenRow,
    CancelAfter,
    ChangeVersionBefore,
    CancelDuringCommit,
    PauseDispatch,
    ReadPostImage,
}

#[derive(Default)]
struct Probe {
    entered_after: Notify,
    dropped_after: Notify,
    deferred_after: Notify,
    entered_deferred: Notify,
    release_deferred: Notify,
    calls: Mutex<Vec<&'static str>>,
    input_lease_held: Arc<AtomicBool>,
}

impl Probe {
    fn assert_input_lease_held(&self) {
        assert!(
            self.input_lease_held.load(Ordering::SeqCst),
            "the transformed create input was dropped early"
        );
    }

    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    fn take_calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

struct ReportDrop<'a>(&'a Notify);

impl Drop for ReportDrop<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[derive(Debug)]
struct Policy;
impl EntityPolicy for Policy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if let Some(ctx) = ctx
                && ctx.item.node.name.node.as_str() == "createOrdinaryWriteRecord"
                && surface == EntityAccessSurface::GraphqlMutation
            {
                let probe = ctx.data_unchecked::<Arc<Probe>>();
                if kind == EntityAccessKind::Write {
                    probe.record("entity");
                    return Ok(ctx.data_opt::<Mode>() != Some(&Mode::RefuseEntity));
                }
                if kind == EntityAccessKind::Read {
                    probe.assert_input_lease_held();
                }
            }
            Ok(true)
        })
    }
}

impl FieldPolicy for Policy {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
        value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if ctx.item.node.name.node.as_str() == "createOrdinaryWriteRecord" && field == "label" {
                assert!(record.is_none());
                assert_eq!(value.unwrap().downcast_ref::<String>().unwrap(), "changed");
                ctx.data_unchecked::<Arc<Probe>>().record("field");
                return Ok(ctx.data_opt::<Mode>() != Some(&Mode::RefuseField));
            }
            Ok(true)
        })
    }
}

impl WriteInputTransform for Policy {
    fn before_create_with_context<'a>(
        &'a self,
        ctx: &'a mut WriteInputContext<'_, '_>,
        input: &'a mut (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let ctx = ctx.graphql_ctx().unwrap();
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            probe.record("transform");
            if ctx.data_opt::<Mode>() == Some(&Mode::RefuseTransform) {
                return Err(async_graphql::Error::new("transform refused")
                    .extend_with(|_, ext| ext.set("code", "CREATE_TRANSFORM_REFUSED")));
            }
            let input = input
                .downcast_mut::<CreateOrdinaryWriteRecordInput>()
                .unwrap();
            input.label = "changed".into();
            assert!(!probe.input_lease_held.swap(true, Ordering::SeqCst));
            input.payload.as_mut().unwrap().input_lease =
                Some(Arc::new(InputLease(Arc::clone(&probe.input_lease_held))));
            Ok(())
        })
    }
}

impl AssuranceRequirementEvaluator for Policy {
    fn enforce(
        &self,
        check: &AssuranceCheck<'_>,
        _: AssuranceActorClass,
        _: &str,
    ) -> async_graphql::Result<()> {
        check.data_opt::<Arc<Probe>>().unwrap().record("assurance");
        if check.data_opt::<Mode>() == Some(&Mode::RefuseAssurance) {
            return Err(async_graphql::Error::new("assurance refused")
                .extend_with(|_, ext| ext.set("code", "STEP_UP_REQUIRED")));
        }
        Ok(())
    }
}

impl RowPolicy for Policy {
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(row.downcast_ref::<OrdinaryWriteRecord>().unwrap().id != "hidden") })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database,
        entity: &'static str,
        policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let record = row.downcast_ref::<OrdinaryWriteRecord>().unwrap();
            if record.id == "created" {
                assert_eq!(record.label, "changed");
                assert_eq!(record.version, 0);
                ctx.unwrap()
                    .data_unchecked::<Arc<Probe>>()
                    .record("written-row");
            }
            if ctx.and_then(|ctx| ctx.data_opt::<Mode>()) == Some(&Mode::ReadPostImage) {
                // Reproduce the legacy callback's separate-connection read.
                // A separate connection cannot see the uncommitted insert.
                // Bound the wait on backends that take a read lock.
                return tokio::time::timeout(
                    Duration::from_millis(200),
                    DefaultBackend::fetch_rows(db.pool(), CREATED, &[]),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .map(|rows| !rows.is_empty())
                .ok_or_else(|| async_graphql::Error::new("post-image pool read timed out"));
            }
            if ctx.and_then(|ctx| ctx.data_opt::<Mode>()) == Some(&Mode::RefuseWrittenRow)
                && record.label == "changed"
            {
                return Ok(false);
            }
            self.can_read_row(ctx, db, entity, policy, surface, row)
                .await
        })
    }

    fn can_write_post_image<'a>(
        &'a self,
        authority: graphql_orm::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database,
        entity: &'static str,
        policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
        mut reader: graphql_orm::graphql::orm::PostImageReader<'a, '_>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if ctx.and_then(|ctx| ctx.data_opt::<Mode>()) != Some(&Mode::ReadPostImage) {
            return self
                .can_write_row_with_authority(authority, ctx, db, entity, policy, surface, row);
        }
        Box::pin(async move {
            let written = row.downcast_ref::<OrdinaryWriteRecord>().unwrap();
            let visible = reader
                .query::<OrdinaryWriteRecord>()
                .fetch_all()
                .await
                .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
            Ok(visible
                .iter()
                .any(|record| record.id == written.id && record.label == written.label))
        })
    }
}

impl MutationHook for Policy {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let ctx = ctx.unwrap();
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_unchecked::<Mode>();
            let created = event.action == ChangeAction::Created;
            if created {
                probe.assert_input_lease_held();
            }
            assert_eq!(event.id, if created { "created" } else { "target" });
            assert_eq!(event.before_state.is_some(), !created);
            let after = matches!(event.phase, MutationPhase::After);
            let sql = if created { CREATED } else { TARGET };
            let rows = tx.fetch_rows(sql, &[]).await.unwrap();
            match event.action {
                ChangeAction::Created => {
                    assert_eq!(event.after_state.is_some(), after);
                    assert_eq!(rows.len(), usize::from(after));
                }
                ChangeAction::Deleted => {
                    assert!(event.after_state.is_none());
                    assert_eq!(
                        rows.len(),
                        usize::from(!after),
                        "target inside hook transaction"
                    );
                }
                ChangeAction::Updated => {
                    assert_eq!(event.after_state.is_some(), after);
                    assert_eq!(rows.len(), 1);
                    assert_eq!(
                        DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                        if after { "changed" } else { "original" }
                    );
                    assert_eq!(
                        DefaultBackend::try_get_i64(&rows[0], "version").unwrap(),
                        if after { 8 } else { 7 }
                    );
                }
            }
            let phase = if after { "after" } else { "before" };
            probe.record(phase);
            // Both hooks can register work. A failure or cancellation must
            // discard everything queued in either phase.
            let deferred = Arc::clone(probe);
            tx.defer(move |_| async move {
                if created && mode == Mode::Commit {
                    deferred.assert_input_lease_held();
                }
                if after && mode == Mode::PauseDispatch {
                    deferred.entered_deferred.notify_one();
                    deferred.release_deferred.notified().await;
                }
                deferred.record(if after {
                    "deferred-after"
                } else {
                    "deferred-before"
                });
                if after {
                    deferred.deferred_after.notify_one();
                }
                Ok::<(), std::convert::Infallible>(())
            });
            if after && mode == Mode::CancelAfter {
                let _drop = ReportDrop(&probe.dropped_after);
                probe.entered_after.notify_one();
                std::future::pending::<()>().await;
            }
            if matches!(
                (after, mode),
                (false, Mode::RefuseBefore) | (true, Mode::RefuseAfter)
            ) {
                let code = match event.action {
                    ChangeAction::Created => "CREATE_HOOK_REFUSED",
                    ChangeAction::Deleted => "DELETE_HOOK_REFUSED",
                    _ => "UPDATE_HOOK_REFUSED",
                };
                return Err(async_graphql::Error::new("write hook refused")
                    .extend_with(|_, ext| ext.set("code", code)));
            }
            if !after && mode == Mode::ChangeVersionBefore {
                tx.execute(
                    "UPDATE ordinary_write_records SET version = 8 WHERE id = 'target'",
                    &[],
                )
                .await
                .unwrap();
            }
            Ok(())
        })
    }
}

async fn notify_write(
    ctx: &async_graphql::Context<'_>,
    pool: &<DefaultBackend as OrmBackend>::Pool,
    row: &OrdinaryWriteRecord,
    action: ChangeAction,
) -> async_graphql::Result<()> {
    let created = action == ChangeAction::Created;
    let probe = ctx.data_unchecked::<Arc<Probe>>();
    if created {
        probe.assert_input_lease_held();
    }
    assert_eq!(row.id, if created { "created" } else { "target" });
    let sql = if created { CREATED } else { TARGET };
    let rows = DefaultBackend::fetch_rows(pool, sql, &[]).await.unwrap();
    match action {
        ChangeAction::Created => {
            assert_eq!(row.version, 0);
            assert_eq!(row.label, "changed");
            assert_eq!(rows.len(), 1);
        }
        ChangeAction::Deleted => {
            assert_eq!(row.version, 7);
            assert!(rows.is_empty());
        }
        ChangeAction::Updated => {
            assert_eq!(row.version, 8);
            assert_eq!(row.label, "changed");
            assert_eq!(rows.len(), 1);
            assert_eq!(
                DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                row.label
            );
        }
    }
    if created {
        probe.assert_input_lease_held();
    }
    probe.record("notify");
    Ok(())
}

async fn rows(db: &Database) -> Vec<(String, i64)> {
    DefaultBackend::fetch_rows(
        db.pool(),
        "SELECT id, version FROM ordinary_write_records ORDER BY id",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|row| {
        (
            DefaultBackend::try_get_string(row, "id").unwrap(),
            DefaultBackend::try_get_i64(row, "version").unwrap(),
        )
    })
    .collect()
}

#[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
async fn journal(db: &Database) -> Vec<graphql_orm::graphql::orm::BackupChange> {
    db.export_changes(graphql_orm::graphql::orm::ChangeWindow {
        after_sequence: None,
        until: i64::MAX,
    })
    .await
    .unwrap()
}

fn assert_error(response: async_graphql::Response, code: &str) {
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from(code)),
        "{response:?}"
    );
}

struct Fixture {
    db: Database,
    #[cfg(feature = "_mssql")]
    _server: owned_mssql::OwnedSqlServer,
    #[cfg(feature = "sqlite")]
    _file: SqliteFile,
    /// Keeps the owned server of a relayed pool alive.
    #[cfg(feature = "postgres")]
    _origin: Option<sqlx::PgPool>,
}

/// Relay TCP connections to `target` from a task on the test's runtime.
///
/// On the current-thread test runtime the relay forwards a reply only after
/// the test task yields. A reply therefore never arrives within the poll that
/// sent its statement, so every round trip, COMMIT included, leaves the
/// caller pending at a point the test can drop it.
#[cfg(any(feature = "postgres", feature = "_mssql"))]
async fn same_thread_relay(target: (String, u16)) -> u16 {
    async fn pump(from: tokio::net::tcp::OwnedReadHalf, to: tokio::net::tcp::OwnedWriteHalf) {
        let mut buffer = vec![0; 16 * 1024];
        loop {
            if from.readable().await.is_err() {
                return;
            }
            let read = match from.try_read(&mut buffer) {
                Ok(0) => return,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(_) => return,
            };
            let mut written = 0;
            while written < read {
                if to.writable().await.is_err() {
                    return;
                }
                match to.try_write(&buffer[written..read]) {
                    Ok(count) => written += count,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => return,
                }
            }
        }
    }

    let listener = tokio::net::TcpListener::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((inbound, _)) = listener.accept().await {
            let target = target.clone();
            tokio::spawn(async move {
                if let Ok(outbound) = tokio::net::TcpStream::connect(target).await {
                    let (inbound_read, inbound_write) = inbound.into_split();
                    let (outbound_read, outbound_write) = outbound.into_split();
                    tokio::spawn(pump(inbound_read, outbound_write));
                    pump(outbound_read, inbound_write).await;
                }
            });
        }
    });
    port
}

/// A request dropped mid-statement can close its pooled connection, and a
/// reconnected `sqlite::memory:` database is empty. Keep the data in a file.
#[cfg(feature = "sqlite")]
struct SqliteFile(std::path::PathBuf);

#[cfg(feature = "sqlite")]
impl SqliteFile {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "graphql-orm-ordinary-write-{}-{}.sqlite",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        )))
    }
}

#[cfg(feature = "sqlite")]
impl Drop for SqliteFile {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn database() -> Fixture {
    database_with_connections(1).await
}

async fn database_with_connections(connections: u32) -> Fixture {
    database_with(connections, false).await
}

/// `relay` routes a server backend's connections through [`same_thread_relay`].
#[cfg_attr(feature = "sqlite", allow(unused_variables))]
async fn database_with(connections: u32, relay: bool) -> Fixture {
    #[cfg(feature = "sqlite")]
    let file = SqliteFile::new();
    #[cfg(feature = "sqlite")]
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(connections)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&file.0)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    let pool = owned_postgres::OwnedPostgres::pool("ordinary-write", connections)
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    let (pool, origin) = if relay {
        let options = pool.connect_options().as_ref().clone();
        let port = same_thread_relay((options.get_host().to_owned(), options.get_port())).await;
        let relayed = sqlx::postgres::PgPoolOptions::new()
            .max_connections(connections)
            .connect_with(options.host("127.0.0.1").port(port))
            .await
            .unwrap();
        (relayed, Some(pool))
    } else {
        (pool, None)
    };
    #[cfg(feature = "_mssql")]
    let owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    #[cfg(feature = "_mssql")]
    let connection_string = if relay {
        const SERVER: &str = "server=tcp:127.0.0.1,";
        let start = owned.connection_string.find(SERVER).unwrap() + SERVER.len();
        let end = start + owned.connection_string[start..].find(';').unwrap();
        let port = owned.connection_string[start..end].parse().unwrap();
        let relay = same_thread_relay(("127.0.0.1".to_owned(), port)).await;
        format!(
            "{}{relay}{}",
            &owned.connection_string[..start],
            &owned.connection_string[end..]
        )
    } else {
        owned.connection_string.clone()
    };
    #[cfg(feature = "_mssql")]
    let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable_with(
        &connection_string,
        graphql_orm::db::mssql::MssqlPoolOptions::new()
            .max_connections(connections as usize)
            .query_timeout(Some(TIMEOUT)),
    )
    .await
    .unwrap();

    let payload_type = if cfg!(feature = "postgres") {
        "JSONB"
    } else {
        "VARCHAR(200)"
    };
    let create_table = format!(
        "CREATE TABLE ordinary_write_records (id VARCHAR(40) NOT NULL PRIMARY KEY, version BIGINT NOT NULL, label VARCHAR(40) NOT NULL, payload {payload_type} NULL)"
    );
    for sql in [
        create_table.as_str(),
        "INSERT INTO ordinary_write_records (id, version, label) VALUES ('target', 7, 'original'), ('hidden', 4, 'hidden')",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(&pool, sql, &[])
            .await
            .unwrap();
    }
    #[cfg(not(feature = "_mssql"))]
    let db = Database::new(pool);
    #[cfg(feature = "_mssql")]
    let db = Database::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    let db = db.with_change_journal();
    let mut db = db.with_request_authority_propagated_to_hooks(true);
    db.set_entity_policy(Policy);
    db.set_field_policy(Policy);
    db.set_write_input_transform(Policy);
    db.set_mutation_hook(Policy);
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    db.ensure_change_journal_recorder(&graphql_orm_entity_metadata())
        .await
        .unwrap();

    Fixture {
        db,
        #[cfg(feature = "_mssql")]
        _server: owned,
        #[cfg(feature = "sqlite")]
        _file: file,
        #[cfg(feature = "postgres")]
        _origin: origin,
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn ordinary_delete_refusal_and_cancellation_roll_back() {
    let fixture = database().await;
    let mut db = fixture.db;
    db.set_row_policy(Policy);
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = |key, version, mode| {
        async_graphql::Request::new(format!(
            r#"mutation {{ deleteOrdinaryWriteRecord(id: "{key}", expectedVersion: {version}) {{ success error errorCode }} }}"#
        ))
        .data(mode)
        .data(AuthSubject::new("delete-test"))
    };

    let guard = DependentDeleteGuard::new("OrdinaryWriteRecord".into(), Default::default());
    let response = schema
        .execute(
            async_graphql::Request::new(
                r#"mutation { deleteOrdinaryWriteRecord(id: "target") { success } }"#,
            )
            .data(guard.clone()),
        )
        .await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0].message,
        "Dependent delete effect plan unavailable"
    );
    assert!(!guard.was_committed());

    for key in ["missing", "hidden"] {
        let response = schema.execute(request(key, 7, Mode::Commit)).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            response.data.into_json().unwrap()["deleteOrdinaryWriteRecord"],
            serde_json::json!({"success": false, "error": "Entity not found", "errorCode": "NOT_FOUND"})
        );
    }
    assert_error(
        schema.execute(request("target", 6, Mode::Commit)).await,
        "CONFLICT",
    );
    assert!(probe.take_calls().is_empty());

    for (mode, calls) in [
        (Mode::RefuseBefore, &["before"][..]),
        (Mode::RefuseAfter, &["before", "after"][..]),
        (Mode::CancelAfter, &["before", "after"][..]),
        (Mode::ChangeVersionBefore, &["before"][..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution = schema.execute(request("target", 7, mode));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("delete completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(
                    events.try_recv().is_err(),
                    "event published while the After hook was pending"
                );
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else if mode == Mode::ChangeVersionBefore {
            let response = schema.execute(request("target", 7, mode)).await;
            assert_eq!(response.errors.len(), 1, "{response:?}");
            assert_eq!(
                response.errors[0].message,
                "authorized delete did not affect the exact locked row"
            );
        } else {
            assert_error(
                schema.execute(request("target", 7, mode)).await,
                "DELETE_HOOK_REFUSED",
            );
        }
        // The only pool slot must accept another transaction and expose the
        // original rows after each refusal or cancellation.
        tokio::time::timeout(TIMEOUT, async {
            let tx = MutationContext::begin(&db, TransactionMode::StateMachine)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            assert_eq!(
                rows(&db).await,
                [("hidden".to_owned(), 4), ("target".to_owned(), 7)]
            );
        })
        .await
        .unwrap();
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), calls);
        #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    let response =
        tokio::time::timeout(TIMEOUT, schema.execute(request("target", 7, Mode::Commit)))
            .await
            .unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["deleteOrdinaryWriteRecord"]["success"],
        true
    );
    assert_eq!(rows(&db).await, [("hidden".to_owned(), 4)]);
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Deleted);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            "before",
            "after",
            "deferred-before",
            "deferred-after",
            "notify"
        ]
    );
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    {
        let entries = journal(&db).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].primary_key, "target");
        assert_eq!(
            entries[0].action,
            graphql_orm::graphql::orm::BackupChangeAction::Delete
        );
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn ordinary_update_refusal_and_cancellation_roll_back() {
    let fixture = database().await;
    let mut db = fixture.db;
    db.set_row_policy(Policy);
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = |key, version, mode| {
        async_graphql::Request::new(format!(
            r#"mutation {{ updateOrdinaryWriteRecord(id: "{key}", input: {{ label: "changed" }}, expectedVersion: {version}) {{ success error errorCode ordinaryWriteRecord {{ label }} }} }}"#
        ))
        .data(mode)
        .data(AuthSubject::new("update-test"))
    };
    for key in ["missing", "hidden"] {
        let response = schema.execute(request(key, 7, Mode::Commit)).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            response.data.into_json().unwrap()["updateOrdinaryWriteRecord"],
            serde_json::json!({"success": false, "error": "Entity not found", "errorCode": "NOT_FOUND", "ordinaryWriteRecord": null})
        );
    }
    assert_error(
        schema.execute(request("target", 6, Mode::Commit)).await,
        "CONFLICT",
    );
    assert!(probe.take_calls().is_empty());

    for (mode, calls) in [
        (Mode::RefuseBefore, &["before"][..]),
        (Mode::RefuseWrittenRow, &["before"][..]),
        (Mode::RefuseAfter, &["before", "after"][..]),
        (Mode::CancelAfter, &["before", "after"][..]),
        (Mode::ChangeVersionBefore, &["before"][..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution = schema.execute(request("target", 7, mode));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("update completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(events.try_recv().is_err());
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else if mode == Mode::RefuseWrittenRow {
            assert_error(
                schema.execute(request("target", 7, mode)).await,
                "FORBIDDEN",
            );
        } else if mode == Mode::ChangeVersionBefore {
            let response = schema.execute(request("target", 7, mode)).await;
            assert_eq!(response.errors.len(), 1, "{response:?}");
            assert_eq!(
                response.errors[0].message,
                "authorized update did not affect the exact locked row"
            );
        } else {
            assert_error(
                schema.execute(request("target", 7, mode)).await,
                "UPDATE_HOOK_REFUSED",
            );
        }
        tokio::time::timeout(TIMEOUT, async {
            let mut tx = MutationContext::begin(&db, TransactionMode::StateMachine)
                .await
                .unwrap();
            let rows = tx.fetch_rows(TARGET, &[]).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                "original"
            );
            assert_eq!(DefaultBackend::try_get_i64(&rows[0], "version").unwrap(), 7);
            tx.rollback().await.unwrap();
        })
        .await
        .unwrap();
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), calls);
        #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    let response =
        tokio::time::timeout(TIMEOUT, schema.execute(request("target", 7, Mode::Commit)))
            .await
            .unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["updateOrdinaryWriteRecord"],
        serde_json::json!({"success": true, "error": null, "errorCode": null, "ordinaryWriteRecord": {"label": "changed"}})
    );
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Updated);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            "before",
            "after",
            "deferred-before",
            "deferred-after",
            "notify"
        ]
    );
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    {
        let entries = journal(&db).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].primary_key, "target");
        assert_eq!(
            entries[0].action,
            graphql_orm::graphql::orm::BackupChangeAction::Update
        );
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn ordinary_create_refusal_and_cancellation_roll_back() {
    let fixture = database().await;
    let mut db = fixture.db;
    let probe = Arc::new(Probe::default());
    let mut assurance = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    assurance
        .require(
            GraphqlOperationKind::Mutation,
            "createOrdinaryWriteRecord",
            "create.assured",
        )
        .unwrap();
    let assurance = Arc::new(assurance.build().unwrap());
    let schema = |db: Database| {
        schema_builder(db)
            .data(Arc::clone(&probe))
            .data(AssuranceEnforcement::new(
                Arc::clone(&assurance),
                Arc::new(Policy),
            ))
            .finish()
    };
    let request = |mode, subject: Option<AuthSubject>| {
        let request = async_graphql::Request::new(CREATE_MUTATION).data(mode);
        if let Some(subject) = subject {
            request.data(subject)
        } else {
            request
        }
    };
    let authorized = || Some(create_subject());
    assert_error(
        schema(db.clone())
            .execute(request(Mode::Commit, authorized()))
            .await,
        "AUTHORIZATION_MISCONFIGURED",
    );
    assert_eq!(probe.take_calls(), ["assurance", "entity"]);

    db.set_row_policy(Policy);
    let schema = schema(db.clone());
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    assert_error(
        schema.execute(request(Mode::Commit, None)).await,
        "UNAUTHENTICATED",
    );
    assert_error(
        schema
            .execute(request(Mode::Commit, Some(AuthSubject::new("create-test"))))
            .await,
        "FORBIDDEN",
    );
    assert!(probe.take_calls().is_empty());

    let prepare = ["assurance", "entity", "transform", "field"];
    let before = [
        "assurance",
        "entity",
        "transform",
        "field",
        "entity",
        "before",
    ];
    let written = [
        "assurance",
        "entity",
        "transform",
        "field",
        "entity",
        "before",
        "written-row",
    ];
    let after = [
        "assurance",
        "entity",
        "transform",
        "field",
        "entity",
        "before",
        "written-row",
        "entity",
        "after",
    ];
    for (mode, code, calls) in [
        (Mode::RefuseAssurance, "STEP_UP_REQUIRED", &prepare[..1]),
        (Mode::RefuseEntity, "FORBIDDEN", &prepare[..2]),
        (
            Mode::RefuseTransform,
            "CREATE_TRANSFORM_REFUSED",
            &prepare[..3],
        ),
        (Mode::RefuseField, "FORBIDDEN", &prepare[..]),
        (Mode::RefuseBefore, "CREATE_HOOK_REFUSED", &before[..]),
        (Mode::RefuseWrittenRow, "FORBIDDEN", &written[..]),
        (Mode::RefuseAfter, "CREATE_HOOK_REFUSED", &after[..]),
        (Mode::CancelAfter, "", &after[..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution = schema.execute(request(mode, authorized()));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("create completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(events.try_recv().is_err());
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else {
            assert_error(schema.execute(request(mode, authorized())).await, code);
        }
        let persisted =
            tokio::time::timeout(TIMEOUT, DefaultBackend::fetch_rows(db.pool(), CREATED, &[]))
                .await
                .unwrap()
                .unwrap();
        assert!(persisted.is_empty());
        assert!(!probe.input_lease_held.load(Ordering::SeqCst));
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), calls);
        #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    let response = schema.execute(request(Mode::Commit, authorized())).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(
        response.data.into_json().unwrap()["createOrdinaryWriteRecord"],
        serde_json::json!({"success": true, "error": null, "errorCode": null, "ordinaryWriteRecord": {"label": "changed"}})
    );
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Created);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            after.as_slice(),
            &["deferred-before", "deferred-after", "notify"]
        ]
        .concat()
    );
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    {
        let entries = journal(&db).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].primary_key, "created");
        assert_eq!(
            entries[0].action,
            graphql_orm::graphql::orm::BackupChangeAction::Create
        );
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn cancelling_create_during_commit_keeps_the_queued_event() {
    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let mut subscriptions = db
        .ensure_event_sender::<graphql_orm::graphql::subscriptions::SubscriptionEvent<OrdinaryWriteRecordChangedEvent>>()
        .subscribe();
    let committing = Arc::new(Notify::new());
    let (release_commit, finish_commit) = std::sync::mpsc::channel();
    {
        let mut conn = db.pool().acquire().await.unwrap();
        let committing = Arc::clone(&committing);
        conn.lock_handle().await.unwrap().set_commit_hook(move || {
            committing.notify_one();
            finish_commit.recv_timeout(TIMEOUT).is_ok()
        });
    }

    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = async_graphql::Request::new(CREATE_MUTATION)
        .data(Mode::CancelDuringCommit)
        .data(create_subject());
    {
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("create completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, committing.notified()) => entered.unwrap(),
        }
        probe.assert_input_lease_held();
        assert!(events.try_recv().is_err());
    }
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    // The dropped request's commit is tracked until its dispatch ends.
    assert_eq!(db.detached_writes_in_flight(), 1);
    release_commit.send(()).unwrap();

    // The commit and dispatch finish even though the request and its
    // transformed input have already been dropped.
    let persisted =
        tokio::time::timeout(TIMEOUT, DefaultBackend::fetch_rows(db.pool(), CREATED, &[]))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(persisted.len(), 1);
    tokio::time::timeout(TIMEOUT, events.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TIMEOUT, subscriptions.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TIMEOUT, probe.deferred_after.notified())
        .await
        .unwrap();
    assert!(events.try_recv().is_err());
    assert!(
        probe
            .take_calls()
            .ends_with(&["deferred-before", "deferred-after"])
    );
    tokio::time::timeout(TIMEOUT, db.drain_detached_writes())
        .await
        .unwrap();
    assert_eq!(db.detached_writes_in_flight(), 0);
}

/// Records the ORM's own trace events on the test's thread.
#[derive(Clone, Default)]
struct OrmTrace(Arc<Mutex<Vec<(tracing::Level, String)>>>);

impl OrmTrace {
    fn errors(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|(level, _)| *level == tracing::Level::ERROR)
            .map(|(_, message)| message.clone())
            .collect()
    }

    #[cfg_attr(feature = "sqlite", allow(dead_code))]
    fn commit_started(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|(_, message)| message.contains("commit started"))
    }
}

impl tracing::Subscriber for OrmTrace {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("graphql_orm::")
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), message.0));
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn failed_commit_after_cancellation_dispatches_nothing_and_is_logged() {
    let trace = OrmTrace::default();
    // The test runtime is single-threaded, so the detached task records here.
    let _trace = tracing::subscriber::set_default(trace.clone());
    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let committing = Arc::new(Notify::new());
    let (refuse_commit, finish_commit) = std::sync::mpsc::channel::<()>();
    {
        let mut conn = db.pool().acquire().await.unwrap();
        let committing = Arc::clone(&committing);
        conn.lock_handle().await.unwrap().set_commit_hook(move || {
            committing.notify_one();
            // A disconnected channel refuses: SQLite rolls the commit back.
            finish_commit.recv_timeout(TIMEOUT).is_ok()
        });
    }

    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = async_graphql::Request::new(CREATE_MUTATION)
        .data(Mode::CancelDuringCommit)
        .data(create_subject());
    {
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("create completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, committing.notified()) => entered.unwrap(),
        }
    }
    assert_eq!(db.detached_writes_in_flight(), 1);
    drop(refuse_commit);

    tokio::time::timeout(TIMEOUT, db.drain_detached_writes())
        .await
        .unwrap();
    assert_eq!(db.detached_writes_in_flight(), 0);
    // Neither the queued event nor any deferred action ran for the rolled
    // back write, and the failure was recorded instead of dropped.
    assert!(events.try_recv().is_err());
    let calls = probe.take_calls();
    assert!(!calls.contains(&"deferred-before"), "{calls:?}");
    assert!(!calls.contains(&"deferred-after"), "{calls:?}");
    assert!(
        DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .is_empty()
    );
    let errors = trace.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("commit was not acknowledged"),
        "{errors:?}"
    );
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn cancelling_after_commit_keeps_in_flight_deferred_work() {
    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = async_graphql::Request::new(CREATE_MUTATION)
        .data(Mode::PauseDispatch)
        .data(create_subject());
    {
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("create completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, probe.entered_deferred.notified()) => entered.unwrap(),
        }
        assert_eq!(
            DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
                .await
                .unwrap()
                .len(),
            1
        );
    }
    probe.release_deferred.notify_one();
    tokio::time::timeout(TIMEOUT, probe.deferred_after.notified())
        .await
        .unwrap();
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn post_image_policy_can_read_its_uncommitted_insert() {
    let fixture = database_with_connections(2).await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let response = schema
        .execute(
            async_graphql::Request::new(CREATE_MUTATION)
                .data(Mode::ReadPostImage)
                .data(create_subject()),
        )
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(probe.take_calls().contains(&"after"));
}

/// Drop a generated create after each wake-up in turn, on every backend.
/// Whatever the drop point, queued events and deferred actions run exactly
/// when the write commits, and a detached write always commits. Which drop
/// lands inside COMMIT depends on timing; the during-commit tests pin that
/// point.
#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn dropping_a_generated_create_at_any_wake_dispatches_only_with_commit() {
    struct Wakes(Notify);
    impl std::task::Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.notify_one();
        }
    }

    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    for wakes in 0.. {
        let wake = Arc::new(Wakes(Notify::new()));
        let waker = std::task::Waker::from(Arc::clone(&wake));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut execution = Box::pin(
            schema.execute(
                async_graphql::Request::new(CREATE_MUTATION)
                    .data(Mode::CancelDuringCommit)
                    .data(create_subject()),
            ),
        );
        let mut polls = 0;
        let completed = loop {
            if let std::task::Poll::Ready(response) = execution.as_mut().poll(&mut cx) {
                assert!(response.errors.is_empty(), "{response:?}");
                break true;
            }
            polls += 1;
            if polls > wakes {
                break false;
            }
            tokio::time::timeout(TIMEOUT, wake.0.notified())
                .await
                .unwrap();
        };
        drop(execution);
        let was_detached = db.detached_writes_in_flight() == 1;
        tokio::time::timeout(TIMEOUT, db.drain_detached_writes())
            .await
            .unwrap();

        let committed = !DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .is_empty();
        let calls = probe.take_calls();
        let dispatched = calls.contains(&"deferred-after");
        let emitted = events.try_recv().is_ok();
        assert!(events.try_recv().is_err());
        assert_eq!(dispatched, committed, "after {wakes} wake-ups: {calls:?}");
        assert_eq!(emitted, committed, "after {wakes} wake-ups");
        if was_detached {
            assert!(committed, "after {wakes} wake-ups");
        }
        if completed {
            assert!(committed);
            break;
        }
        if committed {
            <DefaultBackend as WriteBackend>::execute_with_binds(
                db.pool(),
                "DELETE FROM ordinary_write_records WHERE id = 'created'",
                &[],
            )
            .await
            .unwrap();
        }
    }
}

/// A generated GraphQL create dropped while its COMMIT is in flight still
/// commits and dispatches. The server's reply comes through a relay on this
/// task's runtime, so it cannot arrive within the poll that sent COMMIT.
#[cfg(any(feature = "postgres", feature = "_mssql"))]
#[tokio::test]
#[ignore = "requires a test-owned backend container"]
async fn dropping_a_generated_create_during_commit_keeps_dispatch() {
    let trace = OrmTrace::default();
    let _trace = tracing::subscriber::set_default(trace.clone());
    let fixture = database_with(1, true).await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let mut execution = Box::pin(
        schema.execute(
            async_graphql::Request::new(CREATE_MUTATION)
                .data(Mode::CancelDuringCommit)
                .data(create_subject()),
        ),
    );
    tokio::time::timeout(TIMEOUT, async {
        loop {
            assert!(
                graphql_orm::futures::poll!(execution.as_mut()).is_pending(),
                "the create finished before its commit was observed"
            );
            if trace.commit_started() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(events.try_recv().is_err());
    drop(execution);
    assert_eq!(db.detached_writes_in_flight(), 1);

    tokio::time::timeout(TIMEOUT, db.drain_detached_writes())
        .await
        .unwrap();
    assert_eq!(db.detached_writes_in_flight(), 0);
    events.try_recv().unwrap();
    assert!(
        probe
            .take_calls()
            .ends_with(&["deferred-before", "deferred-after"])
    );
    assert_eq!(
        DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(trace.errors().is_empty(), "{:?}", trace.errors());
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a test-owned PostgreSQL container"]
async fn cancelling_create_during_postgres_commit_keeps_dispatch() {
    use sqlx::Connection;

    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    // A deferred constraint trigger waits at COMMIT on a lock owned by the
    // test connection. Observe that server wait before dropping the request.
    for statement in [
        "CREATE FUNCTION wait_at_commit() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN PERFORM pg_advisory_xact_lock(1021); RETURN NEW; END; $$",
        "CREATE CONSTRAINT TRIGGER wait_at_commit AFTER INSERT ON ordinary_write_records \
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION wait_at_commit()",
    ] {
        sqlx::query(statement).execute(db.pool()).await.unwrap();
    }
    let writer: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let mut blocker = sqlx::PgConnection::connect_with(&db.pool().connect_options())
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_lock(1021)")
        .execute(&mut blocker)
        .await
        .unwrap();
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = async_graphql::Request::new(CREATE_MUTATION)
        .data(Mode::CancelDuringCommit)
        .data(create_subject());
    {
        let waiting = async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid = $1 AND locktype = 'advisory' AND NOT granted)"
                ).bind(writer).fetch_one(&mut blocker).await.unwrap();
                if blocked {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("create completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, waiting) => entered.unwrap(),
        }
        assert!(events.try_recv().is_err());
    }
    sqlx::query("SELECT pg_advisory_unlock(1021)")
        .execute(&mut blocker)
        .await
        .unwrap();
    tokio::time::timeout(TIMEOUT, events.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TIMEOUT, probe.deferred_after.notified())
        .await
        .unwrap();
    assert_eq!(
        DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .len(),
        1
    );
}

#[cfg(feature = "_mssql")]
#[tokio::test]
#[ignore = "requires a test-owned SQL Server container"]
async fn dropping_sql_server_commit_waiter_keeps_dispatch() {
    use graphql_orm::graphql::errors::{MutationOutcome, MutationOutcomeTracker};

    let fixture = database().await;
    let db = &fixture.db;
    let mut tx = MutationContext::begin(db, TransactionMode::Default)
        .await
        .unwrap();
    tx.execute(
        "INSERT INTO ordinary_write_records (id, version, label) VALUES ('created', 0, 'changed')",
        &[],
    )
    .await
    .unwrap();
    #[derive(Clone)]
    struct Committed;
    let mut events = db.ensure_event_sender::<Committed>().subscribe();
    tx.queue_event(Committed);
    let release = Arc::new(Notify::new());
    let delivered = Arc::new(Notify::new());
    tx.defer({
        let release = Arc::clone(&release);
        let delivered = Arc::clone(&delivered);
        move |_| async move {
            release.notified().await;
            delivered.notify_one();
            Ok::<(), std::convert::Infallible>(())
        }
    });
    let outcome = MutationOutcomeTracker::new();
    outcome.write_attempted();
    {
        let commit = tx.commit_and_emit_tracked(Some(&outcome));
        tokio::pin!(commit);
        tokio::time::timeout(TIMEOUT, async {
            // Observe COMMIT entering the driver without a timing delay.
            // Even a fast acknowledgement cannot finish the waiting future
            // before the test allows the deferred action to complete.
            loop {
                assert!(graphql_orm::futures::poll!(commit.as_mut()).is_pending());
                if outcome.outcome() != MutationOutcome::Failed {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
    release.notify_one();
    tokio::time::timeout(TIMEOUT, delivered.notified())
        .await
        .unwrap();
    events.try_recv().unwrap();
    assert_eq!(outcome.outcome(), MutationOutcome::Committed);
    assert_eq!(
        DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .len(),
        1
    );
}
