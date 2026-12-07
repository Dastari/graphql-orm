//! Generated GraphQL nested create pipeline regression tests (#724):
//! parent & child authorization refusals, parent `transient_input` delivery
//! and redaction, `Before`/`After` hook ordering across parent and multiple
//! child relations, rollback on child/hook/DB failure and cancellation (zero
//! parent row persisted, zero journal/event/defer leak), post-image visibility,
//! input lifetime retention through output release, and compile/behavior parity
//! across SQLite, PostgreSQL, and SQL Server.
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

use graphql_orm::async_graphql::ErrorExtensions;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::subscriptions::SubscriptionEvent;
use graphql_orm::prelude::*;
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[allow(dead_code)]
struct OrderPayload {
    tag: String,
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

/// Request-scoped transient input attached to nested-create parent transactions.
#[derive(async_graphql::InputObject, Clone, Debug, PartialEq, Eq)]
struct NestedOrderAuditInput {
    reason: String,
    ephemeral_secret: Option<String>,
}

/// Plain nested-create parent (without `transient_input`) with two child
/// relations (`lines` and `tags`).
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
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "ncp_orders",
        plural = "NcpOrders",
        auth = "required",
        mutation_error_codes,
        write_policy = "ncp.order.write"
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "ncp_orders",
        plural = "NcpOrders",
        auth = "required",
        mutation_error_codes,
        write_policy = "ncp.order.write"
    )
)]
#[graphql_orm(operation_authorization(categories = ["create"], all_scopes = ["ncp.orders.create"]))]
#[graphql(complex)]
struct NcpOrder {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    tenant: String,
    #[graphql_orm(write_policy = "ncp.order.note")]
    note: Option<String>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    #[graphql(skip)]
    payload: Option<OrderPayload>,
    #[relation(
        target = "NcpLine",
        from = ["id", "tenant"],
        to = ["order_id", "tenant"],
        multiple,
        nested_create,
        emit_fk = false
    )]
    #[graphql(skip)]
    #[serde(default)]
    lines: Vec<NcpLine>,
    #[relation(
        target = "NcpTag",
        from = ["id"],
        to = ["order_id"],
        multiple,
        nested_create,
        emit_fk = false
    )]
    #[graphql(skip)]
    #[serde(default)]
    tags: Vec<NcpTag>,
}

/// Nested-create parent WITH `transient_input` on `create`.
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
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "ncp_audited_orders",
        plural = "NcpAuditedOrders",
        auth = "required",
        mutation_error_codes,
        write_policy = "ncp.audited.write",
        transient_input(
            type = "NestedOrderAuditInput",
            on = "create",
            name = "audit",
            max_bytes = 512,
            max_nodes = 16
        )
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "ncp_audited_orders",
        plural = "NcpAuditedOrders",
        auth = "required",
        mutation_error_codes,
        write_policy = "ncp.audited.write",
        transient_input(
            type = "NestedOrderAuditInput",
            on = "create",
            name = "audit",
            max_bytes = 512,
            max_nodes = 16
        )
    )
)]
#[graphql_orm(operation_authorization(categories = ["create"], all_scopes = ["ncp.orders.create"]))]
#[graphql(complex)]
struct NcpAuditedOrder {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    tenant: String,
    #[graphql_orm(skip_input, sensitive)]
    sealed_marker: String,
    #[relation(
        target = "NcpLine",
        from = ["id", "tenant"],
        to = ["order_id", "tenant"],
        multiple,
        nested_create,
        emit_fk = false
    )]
    #[graphql(skip)]
    #[serde(default)]
    lines: Vec<NcpLine>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "ncp_lines",
        plural = "NcpLines",
        auth = "required",
        write_policy = "ncp.line.write",
        nested_create_keys = ["order_id", "tenant"],
        changed_started = true,
        changed_replay = true
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "ncp_lines",
        plural = "NcpLines",
        auth = "required",
        write_policy = "ncp.line.write",
        nested_create_keys = ["order_id", "tenant"],
        changed_started = true,
        changed_replay = true
    )
)]
#[graphql_orm(operation_authorization(categories = ["create"], all_scopes = ["ncp.lines.create"]))]
struct NcpLine {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    order_id: String,
    tenant: String,
    #[graphql_orm(write_policy = "ncp.line.label")]
    label: String,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "ncp_tags",
        plural = "NcpTags",
        auth = "required",
        write_policy = "ncp.tag.write",
        nested_create_keys = ["order_id"]
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "ncp_tags",
        plural = "NcpTags",
        auth = "required",
        write_policy = "ncp.tag.write",
        nested_create_keys = ["order_id"]
    )
)]
#[graphql_orm(operation_authorization(categories = ["create"], all_scopes = ["ncp.tags.create"]))]
struct NcpTag {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    order_id: String,
    name: String,
}

#[cfg(not(feature = "mssql"))]
schema_roots! { query_custom_ops: [], entities: [NcpOrder, NcpAuditedOrder, NcpLine, NcpTag] }
#[cfg(feature = "mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [NcpOrder, NcpAuditedOrder, NcpLine, NcpTag],
    query_custom_ops: [],
    entities: [NcpOrder, NcpAuditedOrder, NcpLine, NcpTag],
}

const TIMEOUT: Duration = Duration::from_secs(10);

fn full_subject() -> AuthSubject {
    AuthSubject::builder("operator")
        .scopes(vec![
            "ncp.orders.create".to_owned(),
            "ncp.lines.create".to_owned(),
            "ncp.tags.create".to_owned(),
        ])
        .build()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Commit,
    RefuseParentAssurance,
    RefuseChildAssurance,
    RefuseParentEntity,
    RefuseChildEntity,
    RefuseParentTransform,
    RefuseChildTransform,
    TamperChildBinding,
    RefuseParentField,
    RefuseChildField,
    RefuseParentBeforeHook,
    RefuseParentAfterHook,
    RefuseParentWrittenRow,
    RefuseChildBeforeHook,
    RefuseChildAfterHook,
    RefuseChildWrittenRow,
    CancelOnChildAfter,
    TriggerChildDbError,
    ReadPostImage,
}

#[derive(Default)]
struct Probe {
    calls: Mutex<Vec<String>>,
    hook_transient_reasons: Mutex<Vec<String>>,
    hook_event_summaries: Mutex<Vec<String>>,
    input_lease_held: Arc<AtomicBool>,
    entered_cancel: Notify,
    dropped_cancel: Notify,
}

impl Probe {
    fn record(&self, step: impl Into<String>) {
        self.calls.lock().unwrap().push(step.into());
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    fn assert_input_lease_held(&self) {
        assert!(
            self.input_lease_held.load(Ordering::SeqCst),
            "transformed parent create input was dropped early"
        );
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

impl AssuranceRequirementEvaluator for Policy {
    fn enforce(
        &self,
        check: &AssuranceCheck<'_>,
        _: AssuranceActorClass,
        policy_id: &str,
    ) -> async_graphql::Result<()> {
        let probe = check.data_opt::<Arc<Probe>>().unwrap();
        let mode = *check.data_opt::<Mode>().unwrap_or(&Mode::Commit);
        probe.record(format!("assurance-{policy_id}"));
        if (policy_id == "ncp.order.assured" && mode == Mode::RefuseParentAssurance)
            || (policy_id == "ncp.line.assured" && mode == Mode::RefuseChildAssurance)
        {
            return Err(async_graphql::Error::new("step-up required")
                .extend_with(|_, ext| ext.set("code", "STEP_UP_REQUIRED")));
        }
        Ok(())
    }
}

impl EntityPolicy for Policy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(ctx) = ctx else {
                return Ok(true);
            };
            if surface != EntityAccessSurface::GraphqlMutation {
                return Ok(true);
            }
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_opt::<Mode>().unwrap_or(&Mode::Commit);
            if kind == EntityAccessKind::Read && entity == "NcpOrder" {
                probe.assert_input_lease_held();
                probe.record("output-read-parent");
                return Ok(true);
            }
            if kind == EntityAccessKind::Write {
                probe.record(format!("entity-{entity}"));
                if (entity == "NcpOrder" || entity == "NcpAuditedOrder")
                    && mode == Mode::RefuseParentEntity
                {
                    return Ok(false);
                }
                if entity == "NcpLine" && mode == Mode::RefuseChildEntity {
                    assert_eq!(ctx.field().name(), "createNcpLine");
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}

impl FieldPolicy for Policy {
    fn ignore_denied_field_write(&self, entity: &'static str, field: &'static str) -> bool {
        entity == "NcpOrder" && field == "note"
    }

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
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_opt::<Mode>().unwrap_or(&Mode::Commit);
            if entity == "NcpOrder" && field == "note" {
                probe.record("field-parent-note");
                return Ok(mode != Mode::RefuseParentField);
            }
            if entity == "NcpLine" && field == "label" {
                probe.record("field-child-label");
                return Ok(mode != Mode::RefuseChildField);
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
            let gql_ctx = ctx.graphql_ctx().unwrap();
            let probe = Arc::clone(gql_ctx.data_unchecked::<Arc<Probe>>());
            let mode = *gql_ctx.data_opt::<Mode>().unwrap_or(&Mode::Commit);
            if let Some(order) = input.downcast_mut::<CreateNcpOrderInput>() {
                probe.record("transform-parent");
                if mode == Mode::RefuseParentTransform {
                    return Err(async_graphql::Error::new("parent transform refused")
                        .extend_with(|_, ext| ext.set("code", "PARENT_TRANSFORM_REFUSED")));
                }
                assert!(!probe.input_lease_held.swap(true, Ordering::SeqCst));
                order.payload = Some(OrderPayload {
                    tag: "p".to_owned(),
                    input_lease: Some(Arc::new(InputLease(Arc::clone(&probe.input_lease_held)))),
                });
            } else if let Some(audited) = input.downcast_mut::<CreateNcpAuditedOrderInput>() {
                probe.record("transform-audited-parent");
                if mode == Mode::RefuseParentTransform {
                    return Err(async_graphql::Error::new("audited transform refused")
                        .extend_with(|_, ext| ext.set("code", "PARENT_TRANSFORM_REFUSED")));
                }
                let transient = ctx
                    .transient_input::<NestedOrderAuditInput>()
                    .expect("parent transient_input must be attached before WriteInputTransform");
                let secret_len = transient.ephemeral_secret.as_deref().map_or(0, str::len);
                audited.sealed_marker = format!("sealed-len-{secret_len}");
                probe.record(format!("transform-transient-{}", transient.reason));
            } else if let Some(line) = input.downcast_mut::<CreateNcpLineInput>() {
                probe.record(format!("transform-line-{}", line.id));
                if mode == Mode::RefuseChildTransform {
                    return Err(async_graphql::Error::new("child transform refused")
                        .extend_with(|_, ext| ext.set("code", "CHILD_TRANSFORM_REFUSED")));
                }
                if mode == Mode::TamperChildBinding {
                    line.tenant = "tampered".to_owned();
                } else if mode == Mode::TriggerChildDbError && line.id == "l2" {
                    line.label = "db_error".to_owned();
                } else {
                    line.label = format!("norm-{}", line.label);
                }
            } else if let Some(tag) = input.downcast_mut::<CreateNcpTagInput>() {
                probe.record(format!("transform-tag-{}", tag.id));
            }
            Ok(())
        })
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
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let ctx = ctx.unwrap();
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_opt::<Mode>().unwrap_or(&Mode::Commit);
            if entity == "NcpOrder" || entity == "NcpAuditedOrder" {
                probe.record("written-parent");
                return Ok(mode != Mode::RefuseParentWrittenRow);
            }
            if let Some(line) = row.downcast_ref::<NcpLine>() {
                assert_eq!(ctx.field().name(), "createNcpLine");
                probe.record(format!("written-line-{}", line.id));
                return Ok(!(mode == Mode::RefuseChildWrittenRow && line.id == "l2"));
            }
            if let Some(tag) = row.downcast_ref::<NcpTag>() {
                assert_eq!(ctx.field().name(), "createNcpTag");
                probe.record(format!("written-tag-{}", tag.id));
            }
            Ok(true)
        })
    }

    fn can_write_post_image<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database,
        entity: &'static str,
        policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
        mut reader: graphql_orm::graphql::orm::PostImageReader<'a, '_>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if ctx.and_then(|c| c.data_opt::<Mode>()) != Some(&Mode::ReadPostImage) {
            return self
                .can_write_row_with_authority(authority, ctx, db, entity, policy, surface, row);
        }
        Box::pin(async move {
            if let Some(order) = row.downcast_ref::<NcpOrder>() {
                let visible = reader
                    .query::<NcpOrder>()
                    .fetch_all()
                    .await
                    .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                return Ok(visible.iter().any(|r| r.id == order.id));
            }
            if let Some(line) = row.downcast_ref::<NcpLine>() {
                let visible_orders = reader
                    .query::<NcpOrder>()
                    .fetch_all()
                    .await
                    .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                let visible_lines = reader
                    .query::<NcpLine>()
                    .fetch_all()
                    .await
                    .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                return Ok(visible_orders.iter().any(|o| o.id == line.order_id)
                    && visible_lines.iter().any(|l| l.id == line.id));
            }
            Ok(true)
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
            let probe = Arc::clone(ctx.data_unchecked::<Arc<Probe>>());
            let mode = *ctx.data_opt::<Mode>().unwrap_or(&Mode::Commit);
            let after = event.phase == MutationPhase::After;
            let phase = if after { "after" } else { "before" };

            if event.entity_name == "NcpOrder" {
                probe.assert_input_lease_held();
            }
            if let Some(audit) = tx.transient_input::<NestedOrderAuditInput>() {
                probe.hook_transient_reasons.lock().unwrap().push(format!(
                    "{}-{}-{}-{}",
                    phase, event.entity_name, event.id, audit.reason
                ));
            }
            let summary = format!(
                "{}-{}-changes={:?}-after={:?}",
                phase,
                event.entity_name,
                event.changes,
                event.after_state.as_ref().map(|s| s.as_json())
            );
            probe.hook_event_summaries.lock().unwrap().push(summary);

            probe.record(format!("{phase}-{}-{}", event.entity_name, event.id));

            // Attempt premature event emission inside the hook; nested create
            // must hold events until commit so rollback leaks nothing.
            tx.emit_queued_events();

            let deferred_probe = Arc::clone(&probe);
            let deferred_label = format!("defer-{phase}-{}-{}", event.entity_name, event.id);
            tx.defer(move |_| async move {
                deferred_probe.record(deferred_label);
                Ok::<(), std::convert::Infallible>(())
            });

            if (event.entity_name == "NcpOrder" || event.entity_name == "NcpAuditedOrder")
                && matches!(
                    (after, mode),
                    (false, Mode::RefuseParentBeforeHook) | (true, Mode::RefuseParentAfterHook)
                )
            {
                return Err(async_graphql::Error::new("parent hook refused")
                    .extend_with(|_, ext| ext.set("code", "PARENT_HOOK_REFUSED")));
            }
            if event.entity_name == "NcpLine" && event.id == "l2" {
                if after && mode == Mode::CancelOnChildAfter {
                    let _drop = ReportDrop(&probe.dropped_cancel);
                    probe.entered_cancel.notify_one();
                    std::future::pending::<()>().await;
                }
                if matches!(
                    (after, mode),
                    (false, Mode::RefuseChildBeforeHook) | (true, Mode::RefuseChildAfterHook)
                ) {
                    return Err(async_graphql::Error::new("child hook refused")
                        .extend_with(|_, ext| ext.set("code", "CHILD_HOOK_REFUSED")));
                }
            }
            Ok(())
        })
    }
}

struct Fixture {
    db: Database,
    #[cfg(feature = "mssql")]
    _server: owned_mssql::OwnedSqlServer,
    #[cfg(feature = "sqlite")]
    _file: SqliteFile,
}

#[cfg(feature = "sqlite")]
struct SqliteFile(std::path::PathBuf);

#[cfg(feature = "sqlite")]
impl SqliteFile {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "graphql-orm-nested-create-pipeline-{}-{}.sqlite",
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

async fn setup_fixture() -> Fixture {
    #[cfg(feature = "sqlite")]
    let file = SqliteFile::new();
    #[cfg(feature = "sqlite")]
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&file.0)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    let pool = owned_postgres::OwnedPostgres::pool("nested-create-pipeline", 2)
        .await
        .unwrap();
    #[cfg(feature = "mssql")]
    let owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    #[cfg(feature = "mssql")]
    let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable_with(
        &owned.connection_string,
        graphql_orm::db::mssql::MssqlPoolOptions::new()
            .max_connections(2)
            .query_timeout(Some(TIMEOUT)),
    )
    .await
    .unwrap();

    let payload_type = if cfg!(feature = "postgres") {
        "JSONB"
    } else {
        "VARCHAR(200)"
    };
    let orders_ddl = format!(
        "CREATE TABLE ncp_orders (\
            id VARCHAR(80) NOT NULL PRIMARY KEY, \
            tenant VARCHAR(80) NOT NULL, \
            note VARCHAR(80) NULL, \
            payload {payload_type} NULL\
        )"
    );
    let statements = [
        orders_ddl.as_str(),
        "CREATE TABLE ncp_audited_orders (\
            id VARCHAR(80) NOT NULL PRIMARY KEY, \
            tenant VARCHAR(80) NOT NULL, \
            sealed_marker VARCHAR(80) NOT NULL\
        )",
        "CREATE TABLE ncp_lines (\
            id VARCHAR(80) NOT NULL PRIMARY KEY, \
            order_id VARCHAR(80) NOT NULL, \
            tenant VARCHAR(80) NOT NULL, \
            label VARCHAR(80) NOT NULL CHECK (label <> 'db_error'), \
            version BIGINT NOT NULL DEFAULT 0\
        )",
        "CREATE TABLE ncp_tags (\
            id VARCHAR(80) NOT NULL PRIMARY KEY, \
            order_id VARCHAR(80) NOT NULL, \
            name VARCHAR(80) NOT NULL\
        )",
    ];
    for sql in statements {
        <DefaultBackend as WriteBackend>::execute_with_binds(&pool, sql, &[])
            .await
            .unwrap();
    }

    #[cfg(not(feature = "mssql"))]
    let db = Database::new(pool);
    #[cfg(feature = "mssql")]
    let db = Database::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    let db = db.with_change_journal();
    let mut db = db.with_request_authority_propagated_to_hooks(true);
    db.set_entity_policy(Policy);
    db.set_field_policy(Policy);
    db.set_write_input_transform(Policy);
    db.set_mutation_hook(Policy);
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    db.ensure_change_journal_recorder(&graphql_orm_entity_metadata())
        .await
        .unwrap();

    Fixture {
        db,
        #[cfg(feature = "mssql")]
        _server: owned,
        #[cfg(feature = "sqlite")]
        _file: file,
    }
}

async fn count_rows(db: &Database, table: &str) -> usize {
    DefaultBackend::fetch_rows(db.pool(), &format!("SELECT id FROM {table}"), &[])
        .await
        .unwrap()
        .len()
}

#[cfg(all(feature = "change-journal", not(feature = "mssql")))]
async fn journal_len(db: &Database) -> usize {
    db.export_changes(graphql_orm::graphql::orm::ChangeWindow {
        after_sequence: None,
        until: i64::MAX,
    })
    .await
    .unwrap()
    .len()
}

fn assert_error_code(response: &async_graphql::Response, code: &str) {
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

fn build_assurance() -> Arc<OperationAssuranceRegistry> {
    let mut builder = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    builder
        .require(
            GraphqlOperationKind::Mutation,
            "createNcpOrder",
            "ncp.order.assured",
        )
        .unwrap();
    builder
        .require(
            GraphqlOperationKind::Mutation,
            "createNcpAuditedOrder",
            "ncp.order.assured",
        )
        .unwrap();
    builder
        .require(
            GraphqlOperationKind::Mutation,
            "createNcpLine",
            "ncp.line.assured",
        )
        .unwrap();
    Arc::new(builder.build().unwrap())
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn nested_create_authorization_ordering_rollback_and_multi_relation_commit() {
    let fixture = setup_fixture().await;
    let mut db = fixture.db;
    let probe = Arc::new(Probe::default());
    let assurance = build_assurance();

    let make_schema = |db: Database| {
        schema_builder(db)
            .data(Arc::clone(&probe))
            .data(AssuranceEnforcement::new(
                Arc::clone(&assurance),
                Arc::new(Policy),
            ))
            .finish()
    };

    let nested_mutation = r#"mutation {
        createNcpOrder(input: {
            id: "o1",
            tenant: "west",
            note: "hello",
            lines: [{ id: "l1", label: "first" }, { id: "l2", label: "second" }],
            tags: [{ id: "t1", name: "urgent" }]
        }) {
            success
            error
            errorCode
            ncpOrder { id tenant note }
        }
    }"#;

    // Missing row-policy provider refuses during parent entity admission.
    let resp = make_schema(db.clone())
        .execute(
            async_graphql::Request::new(nested_mutation)
                .data(Mode::Commit)
                .data(full_subject()),
        )
        .await;
    assert_error_code(&resp, "AUTHORIZATION_MISCONFIGURED");
    assert_eq!(
        probe.take_calls(),
        ["assurance-ncp.order.assured", "entity-NcpOrder"]
    );

    db.set_row_policy(Policy);
    let schema = make_schema(db.clone());
    let mut order_events = db.ensure_event_sender::<NcpOrderChangedEvent>().subscribe();
    let mut line_events = db.ensure_event_sender::<NcpLineChangedEvent>().subscribe();
    let mut tag_events = db.ensure_event_sender::<NcpTagChangedEvent>().subscribe();
    let mut line_replay = db
        .ensure_event_sender::<SubscriptionEvent<NcpLineChangedEvent>>()
        .subscribe();

    // Unauthenticated & missing parent/child scope refusals.
    let resp = schema
        .execute(async_graphql::Request::new(nested_mutation).data(Mode::Commit))
        .await;
    assert_error_code(&resp, "UNAUTHENTICATED");
    assert!(probe.take_calls().is_empty());

    let resp = schema
        .execute(
            async_graphql::Request::new(nested_mutation)
                .data(Mode::Commit)
                .data(AuthSubject::new("no-scopes")),
        )
        .await;
    assert_error_code(&resp, "FORBIDDEN");
    assert!(probe.take_calls().is_empty());

    let missing_child_scope = AuthSubject::builder("operator")
        .scopes(vec!["ncp.orders.create".to_owned()])
        .build();
    let resp = schema
        .execute(
            async_graphql::Request::new(nested_mutation)
                .data(Mode::Commit)
                .data(missing_child_scope),
        )
        .await;
    assert_error_code(&resp, "FORBIDDEN");
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(count_rows(&db, "ncp_orders").await, 0);
    assert_eq!(count_rows(&db, "ncp_lines").await, 0);
    assert_eq!(count_rows(&db, "ncp_tags").await, 0);
    assert!(order_events.try_recv().is_err());
    assert!(line_events.try_recv().is_err());
    assert!(tag_events.try_recv().is_err());
    assert!(line_replay.try_recv().is_err());
    probe.take_calls();

    // Every refusal, hook failure, and DB error rolls back cleanly with zero
    // persisted rows, zero journal rows, and zero emitted events or defers.
    let failure_cases = [
        (Mode::RefuseParentAssurance, Some("STEP_UP_REQUIRED")),
        (Mode::RefuseChildAssurance, Some("STEP_UP_REQUIRED")),
        (Mode::RefuseParentEntity, Some("FORBIDDEN")),
        (Mode::RefuseChildEntity, Some("FORBIDDEN")),
        (
            Mode::RefuseParentTransform,
            Some("PARENT_TRANSFORM_REFUSED"),
        ),
        (Mode::RefuseChildTransform, Some("CHILD_TRANSFORM_REFUSED")),
        (Mode::TamperChildBinding, Some("FORBIDDEN")),
        (Mode::RefuseParentField, Some("FORBIDDEN")),
        (Mode::RefuseChildField, Some("FORBIDDEN")),
        (Mode::RefuseParentBeforeHook, Some("PARENT_HOOK_REFUSED")),
        (Mode::RefuseParentWrittenRow, Some("FORBIDDEN")),
        (Mode::RefuseParentAfterHook, Some("PARENT_HOOK_REFUSED")),
        (Mode::RefuseChildBeforeHook, Some("CHILD_HOOK_REFUSED")),
        (Mode::RefuseChildWrittenRow, Some("FORBIDDEN")),
        (Mode::RefuseChildAfterHook, Some("CHILD_HOOK_REFUSED")),
        (Mode::TriggerChildDbError, None),
    ];
    for (mode, expected_code) in failure_cases {
        probe.take_calls();
        let resp = schema
            .execute(
                async_graphql::Request::new(nested_mutation)
                    .data(mode)
                    .data(full_subject()),
            )
            .await;
        assert_eq!(resp.errors.len(), 1, "mode={mode:?}, resp={resp:?}");
        if let Some(code) = expected_code {
            assert_error_code(&resp, code);
        }
        assert!(
            !probe.input_lease_held.load(Ordering::SeqCst),
            "mode={mode:?} leaked input lease"
        );
        let calls = probe.take_calls();
        assert!(
            calls.iter().all(|c| !c.starts_with("defer-")),
            "mode={mode:?} ran deferred callbacks: {calls:?}"
        );
        assert_eq!(count_rows(&db, "ncp_orders").await, 0, "mode={mode:?}");
        assert_eq!(count_rows(&db, "ncp_lines").await, 0, "mode={mode:?}");
        assert_eq!(count_rows(&db, "ncp_tags").await, 0, "mode={mode:?}");
        #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
        assert_eq!(journal_len(&db).await, 0, "mode={mode:?}");
        assert!(order_events.try_recv().is_err(), "mode={mode:?}");
        assert!(line_events.try_recv().is_err(), "mode={mode:?}");
        assert!(tag_events.try_recv().is_err(), "mode={mode:?}");
        assert!(line_replay.try_recv().is_err(), "mode={mode:?}");
    }

    // Cancelling mid-transaction during the second child's After hook rolls back
    // the parent and first child with zero leaks.
    probe.take_calls();
    {
        let exec = schema.execute(
            async_graphql::Request::new(nested_mutation)
                .data(Mode::CancelOnChildAfter)
                .data(full_subject()),
        );
        tokio::pin!(exec);
        tokio::select! {
            _ = &mut exec => panic!("expected cancellation pause in child After hook"),
            _ = tokio::time::timeout(TIMEOUT, probe.entered_cancel.notified()) => {}
        }
    }
    tokio::time::timeout(TIMEOUT, probe.dropped_cancel.notified())
        .await
        .expect("cancelled nested create future should drop");
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(count_rows(&db, "ncp_orders").await, 0);
    assert_eq!(count_rows(&db, "ncp_lines").await, 0);
    assert_eq!(count_rows(&db, "ncp_tags").await, 0);
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    assert_eq!(journal_len(&db).await, 0);
    assert!(order_events.try_recv().is_err());
    assert!(line_events.try_recv().is_err());
    assert!(tag_events.try_recv().is_err());
    assert!(line_replay.try_recv().is_err());
    let cancel_calls = probe.take_calls();
    assert!(cancel_calls.iter().all(|c| !c.starts_with("defer-")));

    // Parent-only create (zero children): ignored denied optional `note` field
    // is cleared instead of refusing!
    let parent_only_mutation = r#"mutation {
        createNcpOrder(input: {
            id: "o-solo",
            tenant: "west",
            note: "ignored-when-solo"
        }) {
            success
            ncpOrder { id note }
        }
    }"#;
    let resp = schema
        .execute(
            async_graphql::Request::new(parent_only_mutation)
                .data(Mode::RefuseParentField)
                .data(full_subject()),
        )
        .await;
    assert!(resp.errors.is_empty(), "{resp:?}");
    assert_eq!(
        resp.data.into_json().unwrap()["createNcpOrder"],
        serde_json::json!({"success": true, "ncpOrder": {"id": "o-solo", "note": null}})
    );
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(order_events.try_recv().unwrap().id, "o-solo");
    probe.take_calls();

    // Full multi-relation commit: verify exact ordering of admission, transforms,
    // field checks, Before/After hooks across parent + children, deferred callbacks,
    // output read check (holding input lease), events, and journal.
    let resp = schema
        .execute(
            async_graphql::Request::new(nested_mutation)
                .data(Mode::Commit)
                .data(full_subject()),
        )
        .await;
    assert!(resp.errors.is_empty(), "{resp:?}");
    assert_eq!(
        resp.data.into_json().unwrap()["createNcpOrder"],
        serde_json::json!({
            "success": true,
            "error": null,
            "errorCode": null,
            "ncpOrder": {"id": "o1", "tenant": "west", "note": "hello"}
        })
    );
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(count_rows(&db, "ncp_orders").await, 2);
    assert_eq!(count_rows(&db, "ncp_lines").await, 2);
    assert_eq!(count_rows(&db, "ncp_tags").await, 1);
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    assert_eq!(journal_len(&db).await, 5); // o-solo + o1 + l1 + l2 + t1

    let calls = probe.take_calls();
    assert_eq!(
        calls,
        vec![
            "assurance-ncp.order.assured",
            "entity-NcpOrder",
            "transform-parent",
            "field-parent-note",
            "assurance-ncp.line.assured",
            "entity-NcpLine",
            "transform-line-l1",
            "field-child-label",
            "assurance-ncp.line.assured",
            "entity-NcpLine",
            "transform-line-l2",
            "field-child-label",
            "entity-NcpTag",
            "transform-tag-t1",
            "entity-NcpOrder",
            "before-NcpOrder-o1",
            "written-parent",
            "entity-NcpOrder",
            "after-NcpOrder-o1",
            "entity-NcpLine",
            "before-NcpLine-l1",
            "written-line-l1",
            "entity-NcpLine",
            "after-NcpLine-l1",
            "entity-NcpLine",
            "before-NcpLine-l2",
            "written-line-l2",
            "entity-NcpLine",
            "after-NcpLine-l2",
            "entity-NcpTag",
            "before-NcpTag-t1",
            "written-tag-t1",
            "entity-NcpTag",
            "after-NcpTag-t1",
            "defer-before-NcpOrder-o1",
            "defer-after-NcpOrder-o1",
            "defer-before-NcpLine-l1",
            "defer-after-NcpLine-l1",
            "defer-before-NcpLine-l2",
            "defer-after-NcpLine-l2",
            "defer-before-NcpTag-t1",
            "defer-after-NcpTag-t1",
            "output-read-parent",
        ]
    );
    assert_eq!(order_events.try_recv().unwrap().id, "o1");
    assert_eq!(line_events.try_recv().unwrap().id, "l1");
    assert_eq!(line_events.try_recv().unwrap().id, "l2");
    assert_eq!(tag_events.try_recv().unwrap().id, "t1");
    assert_eq!(line_replay.try_recv().unwrap().event.id, "l1");
    assert_eq!(line_replay.try_recv().unwrap().event.id, "l2");

    // Post-image reader sees uncommitted parent and child inside the transaction.
    let post_image_mutation = r#"mutation {
        createNcpOrder(input: {
            id: "o-post",
            tenant: "east",
            lines: [{ id: "l-post", label: "visible" }]
        }) {
            success
            ncpOrder { id }
        }
    }"#;
    let resp = schema
        .execute(
            async_graphql::Request::new(post_image_mutation)
                .data(Mode::ReadPostImage)
                .data(full_subject()),
        )
        .await;
    assert!(resp.errors.is_empty(), "{resp:?}");
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn nested_create_parent_transient_input_delivery_redaction_and_rollback() {
    let fixture = setup_fixture().await;
    let mut db = fixture.db;
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let assurance = build_assurance();
    let schema = schema_builder(db.clone())
        .data(Arc::clone(&probe))
        .data(AssuranceEnforcement::new(
            Arc::clone(&assurance),
            Arc::new(Policy),
        ))
        .finish();
    let mut order_events = db
        .ensure_event_sender::<NcpAuditedOrderChangedEvent>()
        .subscribe();
    let mut line_events = db.ensure_event_sender::<NcpLineChangedEvent>().subscribe();

    // Variable default on transient argument is refused without echoing the secret.
    let default_secret = "never-echo-transient-default-secret";
    let var_default_query = format!(
        r#"mutation ($a: NestedOrderAuditInput = {{ reason: "def", ephemeralSecret: "{default_secret}" }}) {{
            createNcpAuditedOrder(
                input: {{ id: "ao-def", tenant: "west", lines: [{{ id: "al-def", label: "x" }}] }},
                audit: $a
            ) {{ success }}
        }}"#
    );
    let resp = schema
        .execute(
            async_graphql::Request::new(var_default_query)
                .data(Mode::Commit)
                .data(full_subject()),
        )
        .await;
    assert_eq!(resp.errors.len(), 1, "{resp:?}");
    assert!(
        !resp.errors[0].message.contains(default_secret),
        "transient secret leaked in error message: {:?}",
        resp.errors[0].message
    );
    assert_eq!(count_rows(&db, "ncp_audited_orders").await, 0);
    assert_eq!(count_rows(&db, "ncp_lines").await, 0);

    // Transient-input nested create rollback on child failure & child DB error.
    let secret = "ephemeral-top-secret-value-42";
    let transient_mutation = r#"mutation ($audit: NestedOrderAuditInput!) {
        createNcpAuditedOrder(
            input: {
                id: "ao1",
                tenant: "west",
                lines: [{ id: "l1", label: "one" }, { id: "l2", label: "two" }]
            },
            audit: $audit
        ) {
            success
            ncpAuditedOrder { id tenant }
        }
    }"#;
    let vars = async_graphql::Variables::from_json(serde_json::json!({
        "audit": { "reason": "ticket-99", "ephemeralSecret": secret }
    }));

    for mode in [
        Mode::RefuseParentTransform,
        Mode::RefuseChildEntity,
        Mode::RefuseChildAfterHook,
        Mode::TriggerChildDbError,
    ] {
        probe.take_calls();
        probe.hook_transient_reasons.lock().unwrap().clear();
        let resp = schema
            .execute(
                async_graphql::Request::new(transient_mutation)
                    .variables(vars.clone())
                    .data(mode)
                    .data(full_subject()),
            )
            .await;
        assert_eq!(resp.errors.len(), 1, "mode={mode:?}, resp={resp:?}");
        assert!(
            !resp.errors[0].message.contains(secret),
            "transient secret leaked on error for {mode:?}"
        );
        assert_eq!(
            count_rows(&db, "ncp_audited_orders").await,
            0,
            "mode={mode:?}"
        );
        assert_eq!(count_rows(&db, "ncp_lines").await, 0, "mode={mode:?}");
        #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
        assert_eq!(journal_len(&db).await, 0, "mode={mode:?}");
        assert!(order_events.try_recv().is_err(), "mode={mode:?}");
        assert!(line_events.try_recv().is_err(), "mode={mode:?}");
    }

    // Successful commit delivers transient input to parent transform AND parent +
    // child Before/After hooks, redacts sensitive/transient values from events
    // and journal, and commits parent + children atomically.
    probe.take_calls();
    probe.hook_transient_reasons.lock().unwrap().clear();
    probe.hook_event_summaries.lock().unwrap().clear();
    let resp = schema
        .execute(
            async_graphql::Request::new(transient_mutation)
                .variables(vars)
                .data(Mode::Commit)
                .data(full_subject()),
        )
        .await;
    assert!(resp.errors.is_empty(), "{resp:?}");
    assert_eq!(
        resp.data.into_json().unwrap()["createNcpAuditedOrder"],
        serde_json::json!({
            "success": true,
            "ncpAuditedOrder": {"id": "ao1", "tenant": "west"}
        })
    );
    assert_eq!(count_rows(&db, "ncp_audited_orders").await, 1);
    assert_eq!(count_rows(&db, "ncp_lines").await, 2);

    // Verify parent transform received transient input and sealed the marker.
    let marker_rows = DefaultBackend::fetch_rows(
        db.pool(),
        "SELECT sealed_marker FROM ncp_audited_orders WHERE id = 'ao1'",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        DefaultBackend::try_get_string(&marker_rows[0], "sealed_marker").unwrap(),
        format!("sealed-len-{}", secret.len())
    );

    // Verify parent and child hooks all observed the transaction-scoped transient input.
    assert_eq!(
        *probe.hook_transient_reasons.lock().unwrap(),
        vec![
            "before-NcpAuditedOrder-ao1-ticket-99",
            "after-NcpAuditedOrder-ao1-ticket-99",
            "before-NcpLine-l1-ticket-99",
            "after-NcpLine-l1-ticket-99",
            "before-NcpLine-l2-ticket-99",
            "after-NcpLine-l2-ticket-99",
        ]
    );

    // Transient secret never appears in MutationEvent payloads, Changed events, or journal.
    for summary in probe.hook_event_summaries.lock().unwrap().iter() {
        assert!(
            !summary.contains(secret),
            "secret leaked in hook event: {summary}"
        );
    }
    let parent_event = order_events.try_recv().unwrap();
    assert_eq!(parent_event.id, "ao1");
    assert!(!format!("{parent_event:?}").contains(secret));
    assert_eq!(line_events.try_recv().unwrap().id, "l1");
    assert_eq!(line_events.try_recv().unwrap().id, "l2");

    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    {
        let changes = db
            .export_changes(graphql_orm::graphql::orm::ChangeWindow {
                after_sequence: None,
                until: i64::MAX,
            })
            .await
            .unwrap();
        assert_eq!(changes.len(), 3);
        let serialized = serde_json::to_string(&changes).unwrap();
        assert!(
            !serialized.contains(secret),
            "transient secret leaked into change journal"
        );
    }
}

#[cfg(feature = "sqlite")]
mod nested_create_hook_id {
    use graphql_orm::futures::future::BoxFuture;
    use graphql_orm::prelude::*;
    use sqlx::sqlite::{SqliteTypeInfo, SqliteValueRef};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Key(i32);

    impl Key {
        #[allow(clippy::inherent_to_string_shadow_display)]
        fn to_string(self) -> String {
            format!("hook-{}", self.0)
        }
    }

    impl std::fmt::Display for Key {
        fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::fmt::Display::fmt(&self.0, out)
        }
    }

    impl sqlx::Type<sqlx::Sqlite> for Key {
        fn type_info() -> SqliteTypeInfo {
            <String as sqlx::Type<sqlx::Sqlite>>::type_info()
        }
    }

    impl sqlx::Decode<'_, sqlx::Sqlite> for Key {
        fn decode(value: SqliteValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
            let value = <String as sqlx::Decode<'_, sqlx::Sqlite>>::decode(value)?;
            Ok(Self(value.parse()?))
        }
    }

    #[async_graphql::Scalar]
    impl async_graphql::ScalarType for Key {
        fn parse(value: async_graphql::Value) -> async_graphql::InputValueResult<Self> {
            match value {
                async_graphql::Value::String(value) => value
                    .parse::<i32>()
                    .map(Self)
                    .map_err(async_graphql::InputValueError::custom),
                other => Err(async_graphql::InputValueError::expected_type(other)),
            }
        }

        fn to_value(&self) -> async_graphql::Value {
            async_graphql::Value::String(self.0.to_string())
        }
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
        backend = "sqlite",
        table = "hook_orders",
        plural = "HookOrders",
        auth = "required"
    )]
    #[graphql(complex)]
    struct HookOrder {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        id: String,
        code: String,
        #[relation(
            target = "HookLine",
            from = ["id"],
            to = ["order_id"],
            multiple,
            nested_create,
            emit_fk = false
        )]
        #[graphql(skip)]
        #[serde(default)]
        lines: Vec<HookLine>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "hook_lines",
        plural = "HookLines",
        auth = "required",
        nested_create_keys = ["order_id"]
    )]
    struct HookLine {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        id: Key,
        order_id: String,
        note: String,
    }

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        query_custom_ops: [],
        entities: [HookOrder, HookLine]
    }

    #[derive(Clone, Default)]
    struct Seen(Arc<Mutex<Vec<String>>>);

    impl MutationHook for Seen {
        fn on_mutation<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                self.0.lock().unwrap().push(format!(
                    "{}:{:?}:{}",
                    event.entity_name, event.phase, event.id
                ));
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn nested_create_child_uses_inherent_key_to_string_in_both_hooks() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE hook_orders (id TEXT NOT NULL PRIMARY KEY, code TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE hook_lines (id TEXT NOT NULL PRIMARY KEY, order_id TEXT NOT NULL, note TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut db = graphql_orm::db::Database::<graphql_orm::SqliteBackend>::new(pool);
        let seen = Seen::default();
        db.set_mutation_hook(seen.clone());
        let schema = schema_builder(db).finish();
        let request = async_graphql::Request::new(
            r#"mutation {
                createHookOrder(input: {
                    id: "7",
                    code: "c",
                    lines: [{ id: "9", note: "l" }]
                }) {
                    success
                }
            }"#,
        )
        .data(AuthSubject::new("nested-create-hook-id"));
        let response = schema.execute(request).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            *seen.0.lock().unwrap(),
            [
                "HookOrder:Before:7",
                "HookOrder:After:7",
                "HookLine:Before:hook-9",
                "HookLine:After:hook-9",
            ]
        );
    }
}
