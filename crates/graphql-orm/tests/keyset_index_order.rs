//! Keyset reads of `NOT NULL` columns render an order an index can supply (#1517).
//!
//! The reference side of every comparison renders the conservative form: handwritten
//! [`KeysetOrderColumn`] values without `not_null`, which is the SQL every keyset read
//! used before that marker existed.

// This fixture selects one backend per build.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]

#[cfg(feature = "_mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::graphql::orm::{AuthorizedKeysetEntity, DatabaseFilter};
use graphql_orm::graphql::pagination::{KeysetValue, decode_keyset_cursor};
use graphql_orm::prelude::*;
use std::sync::{Arc, Mutex};

// rustfmt indents these nested attributes further on every run.
#[rustfmt::skip]
macro_rules! event_entity {
    ($name:ident, $plural:literal, $keyset:literal) => {
        #[derive(
            GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
        )]
        #[cfg_attr(
            feature = "sqlite",
            graphql_entity(
                backend = "sqlite",
                table = "keyset_events",
                plural = $plural,
                keyset = $keyset,
                auth = "none"
            )
        )]
        #[cfg_attr(
            feature = "postgres",
            graphql_entity(
                backend = "postgres",
                table = "keyset_events",
                plural = $plural,
                keyset = $keyset,
                auth = "none"
            )
        )]
        #[cfg_attr(
            feature = "_mssql",
            graphql_entity(
                backend = "mssql",
                table = "keyset_events",
                plural = $plural,
                keyset = $keyset,
                auth = "none",
                schema_policy = "external_writable"
            )
        )]
        struct $name {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[sortable]
            id: String,
            #[filterable(type = "number")]
            scope: i64,
            #[sortable]
            #[graphql_orm(db_column = "occurred_at")]
            occurred: i64,
            #[filterable(type = "string")]
            #[sortable]
            label: String,
            #[sortable]
            priority: Option<i64>,
        }
    };
}

event_entity!(KeysetEvent, "KeysetEvents", "occurred desc, id desc");
event_entity!(
    KeysetMixedEvent,
    "KeysetMixedEvents",
    "priority asc nulls first, occurred desc, id asc"
);

/// Orders by a stored sort key. That column accepts `NULL` until it is
/// backfilled, although the source field is a plain `String`.
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyset_hosts",
        plural = "KeysetHosts",
        keyset = "address asc, id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyset_hosts",
        plural = "KeysetHosts",
        keyset = "address asc, id asc",
        auth = "none"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "keyset_hosts",
        plural = "KeysetHosts",
        keyset = "address asc, id asc",
        auth = "none",
        schema_policy = "external_writable"
    )
)]
struct KeysetHost {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[sortable]
    #[graphql_orm(
        sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer,
        sort_column = "address__sort"
    )]
    address: String,
}

#[cfg(feature = "sqlite")]
schema_roots! { backend: "sqlite", query_custom_ops: [], entities: [KeysetEvent, KeysetMixedEvent, KeysetHost] }
#[cfg(feature = "postgres")]
schema_roots! { backend: "postgres", query_custom_ops: [], entities: [KeysetEvent, KeysetMixedEvent, KeysetHost] }
#[cfg(feature = "_mssql")]
schema_roots! { backend: "mssql", schema_policy: "external_writable", query_custom_ops: [], entities: [KeysetEvent, KeysetMixedEvent, KeysetHost] }

const DIALECT: DatabaseBackend = <DefaultBackend as OrmBackend>::DIALECT;
/// Cursors that `graphql-orm` 0.327.0 issued for `seed_small`, each after the
/// first five rows of its order.
const OLD_CONFIGURED_CURSOR: &str = "gomk1.7b2276657273696f6e223a312c226f72646572223a22656e746974792d76313a4b65797365744576656e743a76313a6f636375727265645f61743a646573633a6e756c6c735f6c6173742c69643a646573633a6e756c6c735f6c6173743a66696c7465722d76313a36326233346261646463656365323138643731306462386132656634656435393563343135373230323634363665616130303465333536616533323364643936222c2276616c756573223a5b7b2274223a22496e74222c2276223a337d2c7b2274223a22537472696e67222c2276223a22653235227d5d2c22636865636b73756d223a2235346239643265653632366230353330227d";
const OLD_MIXED_CURSOR: &str = "gomk1.7b2276657273696f6e223a312c226f72646572223a22656e746974792d76313a4b65797365744d697865644576656e743a76313a7072696f726974793a6173633a6e756c6c735f66697273742c6f636375727265645f61743a646573633a6e756c6c735f6c6173742c69643a6173633a6e756c6c735f6c6173743a66696c7465722d76313a36326233346261646463656365323138643731306462386132656634656435393563343135373230323634363665616130303465333536616533323364643936222c2276616c756573223a5b7b2274223a224e756c6c227d2c7b2274223a22496e74222c2276223a317d2c7b2274223a22537472696e67222c2276223a22653130227d5d2c22636865636b73756d223a2237326336343463616138663939386165227d";
#[cfg(not(feature = "_mssql"))]
const OLD_RUNTIME_ORDER_CURSOR: &str = "gomk1.7b2276657273696f6e223a312c226f72646572223a2272756e74696d652d6b65797365742d76313a4b65797365744576656e743a5b5b5c227072696f726974795c222c747275652c66616c73655d2c5b5c226f636375727265645f61745c222c66616c73652c66616c73655d2c5b5c2269645c222c747275652c66616c73655d5d3a66696c7465722d76313a36326233346261646463656365323138643731306462386132656634656435393563343135373230323634363665616130303465333536616533323364643936222c2276616c756573223a5b7b2274223a22496e74222c2276223a317d2c7b2274223a22496e74222c2276223a337d2c7b2274223a22537472696e67222c2276223a22653139227d5d2c22636865636b73756d223a2232653566386536366132386530303635227d";
#[cfg(feature = "_mssql")]
const OLD_RUNTIME_ORDER_CURSOR: &str = "gomk1.7b2276657273696f6e223a312c226f72646572223a2272756e74696d652d6b65797365742d76313a4b65797365744576656e743a5b5b5c225b7072696f726974795d5c222c747275652c66616c73655d2c5b5c225b6f636375727265645f61745d5c222c66616c73652c66616c73655d2c5b5c225b69645d5c222c747275652c66616c73655d5d3a66696c7465722d76313a36326233346261646463656365323138643731306462386132656634656435393563343135373230323634363665616130303465333536616533323364643936222c2276616c756573223a5b7b2274223a22496e74222c2276223a317d2c7b2274223a22496e74222c2276223a337d2c7b2274223a22537472696e67222c2276223a22653139227d5d2c22636865636b73756d223a2235393737383731353630613134666466227d";

struct Owned {
    db: Database,
    #[cfg(feature = "postgres")]
    owner: owned_postgres::OwnedPostgres,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Owned {
    async fn start() -> Self {
        #[cfg(feature = "sqlite")]
        return Self {
            db: Database::connect_sqlite("sqlite::memory:").await.unwrap(),
        };
        #[cfg(feature = "postgres")]
        {
            let owner = owned_postgres::OwnedPostgres::start("keyset-index-order").unwrap();
            let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&owner.url)
                .await
                .unwrap();
            Self {
                db: Database::new(pool),
                owner,
            }
        }
        #[cfg(feature = "_mssql")]
        {
            let owner = owned_mssql::OwnedSqlServer::start().await.unwrap();
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &owner.connection_string,
            )
            .await
            .unwrap();
            Self {
                db: Database::builder(pool)
                    .schema_policy(SchemaPolicy::ExternalWritable)
                    .build(),
                owner,
            }
        }
    }

    #[allow(unused_mut)]
    fn finish(mut self) {
        #[cfg(not(feature = "sqlite"))]
        self.owner.cleanup().unwrap();
    }
}

async fn execute(db: &Database, sql: &str) {
    <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), sql, &[])
        .await
        .unwrap();
}

async fn create_table(db: &Database, occurred_null: &str) {
    execute(
        db,
        &format!(
            "CREATE TABLE keyset_events (id {text} NOT NULL PRIMARY KEY, scope BIGINT NOT NULL, \
             occurred_at BIGINT {occurred_null}, label {text} NOT NULL, priority BIGINT NULL)",
            text = if cfg!(feature = "_mssql") {
                "NVARCHAR(40)"
            } else {
                "VARCHAR(40)"
            }
        ),
    )
    .await;
}

/// 24 rows of scope 1 with ties in every column but the key, and four of scope 2.
async fn seed_small(db: &Database) {
    create_table(db, "NOT NULL").await;
    let rows = (0..28)
        .map(|row| {
            let scope = if row < 24 { 1 } else { 2 };
            let priority = if row % 3 == 0 {
                "NULL".to_string()
            } else {
                (row % 4).to_string()
            };
            format!(
                "('e{:02}', {scope}, {}, 'l{}', {priority})",
                (row * 11) % 28,
                row / 5,
                row % 5
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    execute(
        db,
        &format!(
            "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES {rows}"
        ),
    )
    .await;
}

fn event_filter() -> KeysetEventWhereInput {
    KeysetEventWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn mixed_filter() -> KeysetMixedEventWhereInput {
    KeysetMixedEventWhereInput {
        scope: Some(IntFilter {
            eq: Some(1),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The quoted physical column of one field, as the generated metadata spells it.
fn column(api_name: &str) -> &'static str {
    KeysetEvent::KEYSET_FIELDS
        .iter()
        .find(|field| field.api_name == api_name)
        .unwrap()
        .column
}

fn asc(api_name: &str) -> KeysetOrderColumn {
    KeysetOrderColumn::asc(column(api_name))
}

fn desc(api_name: &str) -> KeysetOrderColumn {
    KeysetOrderColumn::desc(column(api_name))
}

/// Values of a cursor, read with the order fingerprint it carries.
fn cursor_values(cursor: &str, len: usize) -> Vec<KeysetValue> {
    let hex = cursor.strip_prefix("gomk1.").unwrap();
    let bytes: Vec<_> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    decode_keyset_cursor(cursor, envelope["order"].as_str().unwrap(), len).unwrap()
}

/// The read with the conservative null rank and null checks on every column.
fn reference<F: DatabaseFilter>(
    filter: &F,
    order: &[KeysetOrderColumn],
    position: Option<(&[KeysetValue], bool)>,
    backward: bool,
    limit: i64,
) -> EntityQuery<KeysetEvent> {
    let mut query = EntityQuery::<KeysetEvent>::new().filter(filter);
    if let Some((values, before)) = position {
        let render = if before {
            graphql_orm::graphql::orm::render_keyset_before
        } else {
            graphql_orm::graphql::orm::render_keyset_after
        };
        let (sql, binds) = render(DIALECT, order, values, query.values.len() + 1).unwrap();
        query = query.where_values(&sql, binds);
    }
    query.order_clauses = order
        .iter()
        .map(|part| if backward { part.reversed() } else { *part }.order_sql())
        .collect();
    query.paginate(&PageInput {
        limit: Some(limit),
        offset: Some(0),
    })
}

async fn reference_ids(
    db: &Database,
    order: &[KeysetOrderColumn],
    position: Option<(&[KeysetValue], bool)>,
    backward: bool,
    limit: i64,
) -> Vec<String> {
    let mut ids: Vec<_> = reference(&event_filter(), order, position, backward, limit)
        .fetch_all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.id)
        .collect();
    if backward {
        ids.reverse();
    }
    ids
}

async fn page<T, F>(
    db: &Database,
    filter: &F,
    order: Option<&[KeysetOrderColumn]>,
    page: KeysetConnectionInput,
) -> Connection<T>
where
    T: AuthorizedKeysetEntity + FromSqlRow<DefaultBackend> + Clone + Send + Sync + 'static,
    F: DatabaseFilter,
{
    EntityQuery::<T>::new()
        .filter(filter)
        .fetch_authorized_keyset_connection_with_order(
            db,
            None,
            None,
            page,
            order.map(<[_]>::to_vec),
        )
        .await
        .unwrap()
}

/// Walk one order at every page size in both directions and compare each page
/// with the conservative rendering resumed from the same position.
///
/// `full_order` is the complete order including the key; `order` is the runtime
/// order to request, or `None` for the configured one.
async fn assert_matches_reference<T, F>(
    db: &Database,
    filter: &F,
    order: Option<&[KeysetOrderColumn]>,
    full_order: &[KeysetOrderColumn],
    id: impl Fn(&T) -> &str,
) where
    T: AuthorizedKeysetEntity + FromSqlRow<DefaultBackend> + Clone + Send + Sync + 'static,
    F: DatabaseFilter,
{
    let expected = reference_ids(db, full_order, None, false, 100).await;
    assert_eq!(expected.len(), 24);
    for size in 1..=25_i64 {
        for backward in [false, true] {
            let mut seen: Vec<String> = Vec::new();
            let mut position = None;
            loop {
                let input = if backward {
                    KeysetConnectionInput {
                        last: Some(size),
                        before: position.clone(),
                        ..Default::default()
                    }
                } else {
                    KeysetConnectionInput {
                        first: Some(size),
                        after: position.clone(),
                        ..Default::default()
                    }
                };
                let page = page::<T, F>(db, filter, order, input).await;
                let ids: Vec<_> = page.edges.iter().map(|e| id(&e.node).to_string()).collect();
                let values = position
                    .as_deref()
                    .map(|cursor| cursor_values(cursor, full_order.len()));
                let reference = reference_ids(
                    db,
                    full_order,
                    values.as_deref().map(|values| (values, backward)),
                    backward,
                    size,
                )
                .await;
                assert_eq!(
                    ids, reference,
                    "size {size}, backward {backward}, {full_order:?}"
                );
                let more = if backward {
                    seen.splice(0..0, ids);
                    position = page.page_info.start_cursor;
                    assert_eq!(page.page_info.has_next_page, seen.len() as i64 > size);
                    page.page_info.has_previous_page
                } else {
                    seen.extend(ids);
                    position = page.page_info.end_cursor;
                    assert_eq!(page.page_info.has_previous_page, seen.len() as i64 > size);
                    page.page_info.has_next_page
                };
                assert_eq!(more, seen.len() < expected.len());
                if !more {
                    break;
                }
            }
            assert_eq!(seen, expected, "size {size}, backward {backward}");
        }
    }
}

#[test]
fn generated_orders_follow_the_column_metadata() {
    for (order, columns) in [
        (KeysetEvent::KEYSET_ORDER, KeysetEvent::columns()),
        (KeysetMixedEvent::KEYSET_ORDER, KeysetMixedEvent::columns()),
        (KeysetHost::KEYSET_ORDER, KeysetHost::columns()),
    ] {
        for part in order {
            let definition = columns
                .iter()
                .find(|definition| {
                    DIALECT.quote_identifier_path(definition.name)
                        == DIALECT.quote_identifier_path(part.column)
                })
                .unwrap();
            assert_eq!(
                part.order_sql().contains(" IS NULL "),
                definition.nullable,
                "{part:?}"
            );
        }
    }
    // The stored sort key of a required field keeps its null handling.
    assert!(
        KeysetHost::KEYSET_ORDER[0]
            .order_sql()
            .contains(" IS NULL ")
    );
    assert_eq!(
        KeysetHost::KEYSET_NOT_NULL_COLUMNS,
        [KeysetHost::KEYSET_ORDER[1].column]
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn every_keyset_path_matches_the_conservative_rendering() {
    let owned = Owned::start().await;
    let db = owned
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 3, 100));
    seed_small(&db).await;

    let configured = [desc("occurred"), desc("id")];
    assert_matches_reference::<KeysetEvent, _>(&db, &event_filter(), None, &configured, |row| {
        &row.id
    })
    .await;
    let mixed = [asc("priority").nulls_first(), desc("occurred"), asc("id")];
    assert_matches_reference::<KeysetMixedEvent, _>(&db, &mixed_filter(), None, &mixed, |row| {
        &row.id
    })
    .await;
    // Runtime orders: the second list is the order with the key suffix appended.
    for (order, full) in [
        (vec![asc("occurred")], vec![asc("occurred"), asc("id")]),
        (
            vec![desc("occurred"), asc("id")],
            vec![desc("occurred"), asc("id")],
        ),
        // A caller cannot drop the null handling of a nullable column: the
        // entity's own metadata decides.
        (
            vec![asc("priority").not_null(), desc("label")],
            vec![asc("priority"), desc("label"), asc("id")],
        ),
        (
            vec![desc("priority"), asc("occurred"), desc("id")],
            vec![desc("priority"), asc("occurred"), desc("id")],
        ),
        (
            vec![
                asc("label"),
                desc("priority").nulls_first(),
                desc("occurred"),
            ],
            vec![
                asc("label"),
                desc("priority").nulls_first(),
                desc("occurred"),
                asc("id"),
            ],
        ),
    ] {
        assert_matches_reference::<KeysetEvent, _>(
            &db,
            &event_filter(),
            Some(&order),
            &full,
            |row| &row.id,
        )
        .await;
    }

    // The scan and the transaction page resume through their own code paths.
    let expected = reference_ids(&db, &configured, None, false, 100).await;
    for size in [1, 4, 5, 24, 25] {
        let mut seen = Vec::new();
        let mut after = None;
        loop {
            let page = KeysetEvent::authorized_scan(
                &db,
                event_filter(),
                AuthorizedScanInput {
                    limit: Some(size),
                    after,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            seen.extend(page.nodes.into_iter().map(|row| row.id));
            after = page.page_info.continuation;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(seen, expected, "scan size {size}");

        for backward in [false, true] {
            let seen = db
                .transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        let mut seen: Vec<String> = Vec::new();
                        let mut position = None;
                        loop {
                            let input = if backward {
                                KeysetConnectionInput {
                                    last: Some(size),
                                    before: position,
                                    ..Default::default()
                                }
                            } else {
                                KeysetConnectionInput {
                                    first: Some(size),
                                    after: position,
                                    ..Default::default()
                                }
                            };
                            let page = tx
                                .keyset_connection_page::<KeysetEvent>(event_filter(), input)
                                .await
                                .unwrap();
                            let ids = page.edges.into_iter().map(|edge| edge.node.id);
                            let more = if backward {
                                seen.splice(0..0, ids);
                                position = page.page_info.start_cursor;
                                page.page_info.has_previous_page
                            } else {
                                seen.extend(ids);
                                position = page.page_info.end_cursor;
                                page.page_info.has_next_page
                            };
                            if !more {
                                return Ok(seen);
                            }
                        }
                    })
                })
                .await
                .unwrap();
            assert_eq!(
                seen, expected,
                "transaction size {size}, backward {backward}"
            );
        }
    }
    owned.finish();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn cursors_keep_their_format_and_resume_after_the_upgrade() {
    let owned = Owned::start().await;
    let db = &owned.db;
    seed_small(db).await;
    let first = || KeysetConnectionInput {
        first: Some(5),
        ..Default::default()
    };
    let runtime_order = [asc("priority"), desc("occurred")];

    let configured = page::<KeysetEvent, _>(db, &event_filter(), None, first()).await;
    let mixed = page::<KeysetMixedEvent, _>(db, &mixed_filter(), None, first()).await;
    let runtime = page::<KeysetEvent, _>(db, &event_filter(), Some(&runtime_order), first()).await;
    assert_eq!(
        [
            configured.page_info.end_cursor.as_deref(),
            mixed.page_info.end_cursor.as_deref(),
            runtime.page_info.end_cursor.as_deref(),
        ],
        [
            Some(OLD_CONFIGURED_CURSOR),
            Some(OLD_MIXED_CURSOR),
            Some(OLD_RUNTIME_ORDER_CURSOR),
        ]
    );

    let resume = |cursor: &str, backward: bool| {
        if backward {
            KeysetConnectionInput {
                last: Some(50),
                before: Some(cursor.into()),
                ..Default::default()
            }
        } else {
            KeysetConnectionInput {
                first: Some(50),
                after: Some(cursor.into()),
                ..Default::default()
            }
        }
    };
    for backward in [false, true] {
        let range = if backward { 0..4 } else { 5..24 };
        let order = [desc("occurred"), desc("id")];
        let rest = page::<KeysetEvent, _>(
            db,
            &event_filter(),
            None,
            resume(OLD_CONFIGURED_CURSOR, backward),
        )
        .await;
        assert_eq!(
            rest.edges
                .into_iter()
                .map(|e| e.node.id)
                .collect::<Vec<_>>(),
            reference_ids(db, &order, None, false, 100).await[range.clone()]
        );
        let order = [asc("priority").nulls_first(), desc("occurred"), asc("id")];
        let rest = page::<KeysetMixedEvent, _>(
            db,
            &mixed_filter(),
            None,
            resume(OLD_MIXED_CURSOR, backward),
        )
        .await;
        assert_eq!(
            rest.edges
                .into_iter()
                .map(|e| e.node.id)
                .collect::<Vec<_>>(),
            reference_ids(db, &order, None, false, 100).await[range.clone()]
        );
        let order = [asc("priority"), desc("occurred"), asc("id")];
        let rest = page::<KeysetEvent, _>(
            db,
            &event_filter(),
            Some(&runtime_order),
            resume(OLD_RUNTIME_ORDER_CURSOR, backward),
        )
        .await;
        assert_eq!(
            rest.edges
                .into_iter()
                .map(|e| e.node.id)
                .collect::<Vec<_>>(),
            reference_ids(db, &order, None, false, 100).await[range]
        );
    }
    owned.finish();
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<String>>>);

impl ReadQueryObserver for Capture {
    fn on_read(&self, sql: &str, _rows: usize) {
        self.0.lock().unwrap().push(sql.to_string());
    }
}

impl Capture {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

struct ScopePolicy;

impl RowPolicy for ScopePolicy {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async {
            Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                DefaultBackend,
                _,
            >(&event_filter())?))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

/// Remove the null rank and the null checks of `columns` from conservative SQL.
fn without_null_handling(sql: &str, columns: &[&str]) -> String {
    let mut sql = sql.to_string();
    for column in columns {
        for rank in [(1, 0), (0, 1)] {
            sql = sql.replace(
                &format!(
                    "CASE WHEN {column} IS NULL THEN {} ELSE {} END ASC, ",
                    rank.0, rank.1
                ),
                "",
            );
        }
        for check in [
            format!("({column} IS NULL OR {column} "),
            format!("({column} IS NOT NULL AND {column} "),
        ] {
            while let Some(start) = sql.find(&check) {
                let end = start + sql[start..].find(')').unwrap();
                sql.remove(end);
                sql.replace_range(start..start + check.len(), &format!("{column} "));
            }
        }
    }
    sql
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn statements_differ_only_in_the_null_rank_and_null_checks() {
    let owned = Owned::start().await;
    seed_small(&owned.db).await;
    let capture = Capture::default();
    let mut db = owned.db.clone().with_read_query_observer(capture.clone());
    db.set_row_policy(ScopePolicy);
    // The caller's filter and the row policy are separate predicates.
    let filter = KeysetEventWhereInput {
        label: Some(StringFilter {
            ne: Some("l9".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let visibility = ReadVisibility::Complete(
        ReadPredicate::from_filter::<DefaultBackend, _>(&event_filter()).unwrap(),
    );
    let (id, occurred) = (column("id"), column("occurred"));
    for (order, not_null) in [
        (vec![desc("occurred"), desc("id")], vec![occurred, id]),
        (
            vec![asc("priority"), desc("occurred"), asc("id")],
            vec![occurred, id],
        ),
    ] {
        let first = page::<KeysetEvent, _>(
            &db,
            &filter,
            Some(&order),
            KeysetConnectionInput {
                first: Some(5),
                ..Default::default()
            },
        )
        .await;
        let cursor = first.page_info.end_cursor.unwrap();
        for (position, backward) in [(false, false), (true, false), (false, true), (true, true)] {
            capture.take();
            let cursor = position.then(|| cursor.clone());
            let input = if backward {
                KeysetConnectionInput {
                    last: Some(4),
                    before: cursor.clone(),
                    ..Default::default()
                }
            } else {
                KeysetConnectionInput {
                    first: Some(4),
                    after: cursor.clone(),
                    ..Default::default()
                }
            };
            page::<KeysetEvent, _>(&db, &filter, Some(&order), input).await;
            let rendered = capture.take().remove(0);

            let values = cursor.map(|cursor| cursor_values(&cursor, order.len()));
            reference(
                &filter,
                &order,
                values.as_deref().map(|values| (values, backward)),
                backward,
                5,
            )
            .with_read_visibility(&visibility)
            .unwrap()
            .fetch_all(&db)
            .await
            .unwrap();
            let conservative = capture.take().remove(0);
            assert_ne!(rendered, conservative);
            assert_eq!(rendered, without_null_handling(&conservative, &not_null));
            for column in not_null.iter() {
                assert!(!rendered.contains(&format!("{column} IS ")), "{rendered}");
            }
            // The nullable column keeps its rank.
            assert_eq!(
                rendered.contains(&format!("CASE WHEN {} IS NULL", column("priority"))),
                order.len() == 3
            );
        }
    }
    owned.finish();
}

/// 20 scopes of 400 rows and the index that matches filter plus order.
async fn seed_indexed(db: &Database) {
    create_table(db, "NOT NULL").await;
    for scope in 1..=20 {
        let rows = (0..400)
            .map(|row| {
                format!(
                    "('e{scope:02}{:05}', {scope}, {}, 'label', NULL)",
                    row * 7 % 400,
                    row / 3
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        execute(
            db,
            &format!(
                "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES {rows}"
            ),
        )
        .await;
    }
    execute(
        db,
        "CREATE INDEX keyset_events_order ON keyset_events (scope, occurred_at DESC, id DESC)",
    )
    .await;
    #[cfg(feature = "postgres")]
    execute(db, "ANALYZE keyset_events").await;
    #[cfg(feature = "_mssql")]
    execute(db, "UPDATE STATISTICS keyset_events WITH FULLSCAN").await;
}

/// The plan of one captured statement: whether it sorts, and how many rows or
/// pages it read where the backend counts them.
#[derive(Debug)]
struct Plan {
    #[allow(dead_code)] // Read through `Debug` when an assertion fails.
    text: String,
    sorts: bool,
    uses_index: bool,
    #[cfg_attr(feature = "sqlite", allow(dead_code))]
    read: Option<i64>,
}

#[cfg(feature = "sqlite")]
async fn plan(db: &Database, sql: &str, _values: &[SqlValue]) -> Plan {
    use graphql_orm::sqlx::Row;
    let rows = graphql_orm::sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
        .fetch_all(db.pool())
        .await
        .unwrap();
    let text = rows
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join("\n");
    Plan {
        sorts: text.contains("TEMP B-TREE"),
        uses_index: text.contains("INDEX keyset_events_order (scope=?"),
        read: None,
        text,
    }
}

#[cfg(feature = "postgres")]
async fn plan(db: &Database, sql: &str, values: &[SqlValue]) -> Plan {
    use graphql_orm::sqlx::Row;
    fn walk(node: &serde_json::Value, scanned: &mut i64) {
        if node["Relation Name"].is_string() {
            *scanned += (node["Actual Rows"].as_f64().unwrap()
                + node["Rows Removed by Filter"].as_f64().unwrap_or(0.0))
                as i64;
        }
        for child in node["Plans"].as_array().into_iter().flatten() {
            walk(child, scanned);
        }
    }
    let rows = DefaultBackend::fetch_rows(
        db.pool(),
        &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) {sql}"),
        values,
    )
    .await
    .unwrap();
    let json: serde_json::Value = rows[0].get(0);
    let mut read = 0;
    walk(&json[0]["Plan"], &mut read);
    let text = json.to_string();
    Plan {
        sorts: text.contains("Sort"),
        uses_index: text.contains("keyset_events_order"),
        read: Some(read),
        text,
    }
}

/// SQL Server ran the statement itself already; its cached plan and counters
/// describe that execution.
#[cfg(feature = "_mssql")]
async fn plan(db: &Database, sql: &str, _values: &[SqlValue]) -> Plan {
    let rows = DefaultBackend::fetch_rows(
        db.pool(),
        "SELECT CAST(p.query_plan AS NVARCHAR(MAX)) AS plan_xml, s.last_logical_reads AS pages \
         FROM sys.dm_exec_query_stats s CROSS APPLY sys.dm_exec_sql_text(s.sql_handle) t \
         CROSS APPLY sys.dm_exec_query_plan(s.plan_handle) p \
         WHERE CHARINDEX(@P1, t.text) > 0 ORDER BY s.last_execution_time DESC",
        &[SqlValue::String(sql.into())],
    )
    .await
    .unwrap();
    let text = rows[0].try_get::<String, _>("plan_xml").unwrap();
    Plan {
        sorts: text.contains("PhysicalOp=\"Sort\"") || text.contains("LogicalOp=\"TopN Sort\""),
        uses_index: text.contains("Index=\"[keyset_events_order]\""),
        read: Some(rows[0].try_get::<i64, _>("pages").unwrap()),
        text,
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn a_matching_index_supplies_the_order_without_a_sort() {
    let owned = Owned::start().await;
    seed_indexed(&owned.db).await;
    let capture = Capture::default();
    let db = owned.db.clone().with_read_query_observer(capture.clone());
    let scope = SqlValue::Int(1);

    let first = KeysetEvent::keyset_page(
        &db,
        event_filter(),
        KeysetPageInput {
            limit: Some(10),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(first.edges.len(), 10);
    let sql = capture.take().remove(0);
    let first_plan = plan(&db, &sql, std::slice::from_ref(&scope)).await;
    assert!(!first_plan.sorts && first_plan.uses_index, "{first_plan:?}");
    // PostgreSQL counts the rows it scanned: the page and its look-ahead row.
    #[cfg(feature = "postgres")]
    assert_eq!(first_plan.read, Some(11), "{first_plan:?}");
    // SQL Server counts pages: at most a few per returned row for its lookup,
    // never the 400 lookups or the table scan that sorting the scope needs.
    #[cfg(feature = "_mssql")]
    assert!(first_plan.read.unwrap() <= 50, "{first_plan:?}");

    // A resumed page keeps the index order too. It may still step over the rows
    // before its position, so only the absence of a sort is asserted.
    let last = first.edges.last().unwrap();
    let (occurred, id) = (
        SqlValue::Int(last.node.occurred),
        SqlValue::String(last.node.id.clone()),
    );
    KeysetEvent::keyset_page(
        &db,
        event_filter(),
        KeysetPageInput {
            limit: Some(10),
            after: first.page_info.end_cursor.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let sql = capture.take().remove(0);
    let resumed = plan(&db, &sql, &[scope.clone(), occurred.clone(), occurred, id]).await;
    assert!(!resumed.sorts && resumed.uses_index, "{resumed:?}");

    // The reverse order is the same index read backward.
    KeysetEvent::keyset_connection_page(
        &db,
        event_filter(),
        KeysetConnectionInput {
            last: Some(10),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let sql = capture.take().remove(0);
    let tail = plan(&db, &sql, std::slice::from_ref(&scope)).await;
    assert!(!tail.sorts && tail.uses_index, "{tail:?}");

    // A generated runtime order takes the same path, key suffix included.
    KeysetEvent::keyset_page_ordered(
        &db,
        event_filter(),
        Some(
            KeysetEventKeysetOrderByInput::ordered([(
                KeysetEventOrderField::Occurred,
                OrderDirection::Asc,
            )])
            .unwrap(),
        ),
        KeysetPageInput {
            limit: Some(10),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let sql = capture.take().remove(0);
    assert!(!sql.contains("IS NULL"), "{sql}");
    owned.finish();
}

/// Runtime-schema reads render their own order and cursor predicate.
#[cfg(not(feature = "_mssql"))]
mod runtime_schema {
    use super::*;
    use graphql_orm::graphql::orm::{
        CollectionId, FieldId, RuntimeCollection, RuntimeCollectionHandle, RuntimeField,
        RuntimeFieldHandle, RuntimeNullPlacement, RuntimeOrder, RuntimeOrderDirection,
        RuntimeOrderInput, RuntimeOrderTerm, RuntimePageRequest, RuntimeQueryLimits,
        RuntimeScalarOperator, RuntimeSchema, RuntimeValue, RuntimeValueKind,
        ValidatedRuntimeSchema,
    };

    /// Issued by `graphql-orm` 0.327.0 after the first five rows of
    /// `priority asc nulls last, occurred desc, id asc`.
    const OLD_CURSOR: &str = "gormrq1.7b2276657273696f6e223a312c22736368656d61223a2232383238363262626232383766633462222c22636f6c6c656374696f6e223a226576656e7473222c226f72646572223a5b5b227072696f72697479222c22617363222c226c617374225d2c5b226f63637572726564222c2264657363222c226c617374225d2c5b226964222c22617363222c226c617374225d5d2c2276616c756573223a5b7b22696e7465676572223a317d2c7b22696e7465676572223a337d2c7b22737472696e67223a22653139227d5d2c22636865636b73756d223a2232623661616336393435343433333236227d";

    struct Events {
        schema: ValidatedRuntimeSchema,
        collection: RuntimeCollectionHandle,
    }

    impl Events {
        fn new() -> Self {
            let field = |id: &str, column: &str, value_kind, nullable| RuntimeField {
                description: None,
                classification: None,
                export: None,
                id: FieldId::new(id).unwrap(),
                api_name: id.to_string(),
                physical_column: column.to_string(),
                value_kind,
                nullable,
                unique: false,
                filterable: true,
                sortable: true,
                generated: false,
                default: None,
                format: None,
                auto_timestamp: None,
                auto_actor: None,
            };
            let id = FieldId::new("id").unwrap();
            let schema = RuntimeSchema {
                repository_only: false,
                format_version: 1,
                collections: vec![RuntimeCollection {
                    node_identity: None,
                    live_subscriptions: None,
                    description: None,
                    classification: None,
                    id: CollectionId::new("events").unwrap(),
                    api_type_name: "Event".to_string(),
                    api_plural_name: "Events".to_string(),
                    physical_table: "keyset_events".to_string(),
                    primary_key: vec![id.clone()],
                    append_only: false,
                    retention_purge: false,
                    fields: vec![
                        field("id", "id", RuntimeValueKind::String, false),
                        field("scope", "scope", RuntimeValueKind::Integer, false),
                        field("occurred", "occurred_at", RuntimeValueKind::Integer, false),
                        field("label", "label", RuntimeValueKind::String, false),
                        field("priority", "priority", RuntimeValueKind::Integer, true),
                    ],
                    relations: vec![],
                    indexes: vec![],
                    composite_unique: vec![],
                    default_order: vec![RuntimeOrderTerm {
                        field: id,
                        direction: RuntimeOrderDirection::Asc,
                    }],
                    label_fields: Vec::new(),
                    search: None,
                }],
            }
            .validate()
            .unwrap();
            let collection = schema
                .resolve_collection(&CollectionId::new("events").unwrap())
                .unwrap();
            Self { schema, collection }
        }

        fn field(&self, id: &str) -> RuntimeFieldHandle {
            self.schema
                .resolve_field(&self.collection, &FieldId::new(id).unwrap())
                .unwrap()
        }

        /// The same order as `columns`, spelled with runtime field handles.
        fn order(&self, terms: &[(&str, KeysetOrderColumn)]) -> RuntimeOrder {
            let terms = terms
                .iter()
                .map(|(id, column)| RuntimeOrderInput {
                    field: self.field(id),
                    direction: match column.direction {
                        KeysetDirection::Asc => RuntimeOrderDirection::Asc,
                        KeysetDirection::Desc => RuntimeOrderDirection::Desc,
                    },
                    nulls: match column.nulls {
                        KeysetNulls::First => RuntimeNullPlacement::First,
                        KeysetNulls::Last => RuntimeNullPlacement::Last,
                    },
                })
                .collect();
            self.schema
                .runtime_order(&self.collection, Some(terms), RuntimeQueryLimits::default())
                .unwrap()
        }

        /// Ids of one page in order, its boundary cursors, and whether rows remain
        /// in the direction of travel.
        async fn page(
            &self,
            db: &Database,
            order: &RuntimeOrder,
            page: RuntimePageRequest,
        ) -> (Vec<String>, Option<String>, Option<String>, bool) {
            let limits = RuntimeQueryLimits::default();
            let backward = matches!(page, RuntimePageRequest::Last { .. });
            let filter = self
                .schema
                .runtime_compare(
                    &self.collection,
                    &self.field("scope"),
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::Integer(1),
                    limits,
                )
                .unwrap();
            let projection = self
                .schema
                .resolve_projection(&self.collection, &[self.field("id")])
                .unwrap();
            let request = self
                .schema
                .runtime_read_request(
                    &self.collection,
                    &projection,
                    Some(filter),
                    order.clone(),
                    page,
                    false,
                    limits,
                )
                .unwrap();
            let page = db.execute_runtime_read(&request, None).await.unwrap();
            let id = self.field("id");
            (
                page.edges
                    .iter()
                    .map(|edge| edge.node.string(&id).unwrap().to_string())
                    .collect(),
                page.page_info.start_cursor,
                page.page_info.end_cursor,
                if backward {
                    page.page_info.has_previous_page
                } else {
                    page.page_info.has_next_page
                },
            )
        }
    }

    #[tokio::test]
    #[cfg_attr(
        not(feature = "sqlite"),
        ignore = "requires a disposable database container"
    )]
    async fn runtime_pages_match_the_conservative_rendering() {
        let owned = Owned::start().await;
        let db = &owned.db;
        seed_small(db).await;
        let events = Events::new();
        for terms in [
            vec![("occurred", desc("occurred")), ("id", desc("id"))],
            vec![("occurred", asc("occurred")), ("id", asc("id"))],
            vec![
                ("priority", asc("priority")),
                ("occurred", desc("occurred")),
                ("id", asc("id")),
            ],
            vec![
                ("priority", desc("priority").nulls_first()),
                ("label", asc("label")),
                ("id", desc("id")),
            ],
            // `NULLS FIRST` on a column that has none changes nothing.
            vec![
                ("label", desc("label").nulls_first()),
                ("priority", asc("priority")),
                ("id", asc("id")),
            ],
        ] {
            let order = events.order(&terms);
            let columns: Vec<_> = terms.iter().map(|(_, column)| *column).collect();
            let expected = reference_ids(db, &columns, None, false, 100).await;
            assert_eq!(expected.len(), 24);
            for size in 1..=25 {
                for backward in [false, true] {
                    let mut seen = Vec::new();
                    let mut position = None;
                    loop {
                        let request = if backward {
                            RuntimePageRequest::last(size, position)
                        } else {
                            RuntimePageRequest::first(size, position)
                        };
                        let (ids, start, end, more) = events.page(db, &order, request).await;
                        assert!(ids.len() as i64 <= size);
                        if backward {
                            seen.splice(0..0, ids);
                            position = start;
                        } else {
                            seen.extend(ids);
                            position = end;
                        }
                        if !more {
                            break;
                        }
                        assert!(seen.len() < expected.len());
                    }
                    assert_eq!(
                        seen, expected,
                        "size {size}, backward {backward}, {terms:?}"
                    );
                }
            }
        }

        let terms = [
            ("priority", asc("priority")),
            ("occurred", desc("occurred")),
        ];
        let order = events.order(&terms);
        let expected = reference_ids(
            db,
            &[asc("priority"), desc("occurred"), asc("id")],
            None,
            false,
            100,
        )
        .await;
        let (_, _, end, _) = events
            .page(db, &order, RuntimePageRequest::first(5, None))
            .await;
        assert_eq!(end.as_deref(), Some(OLD_CURSOR));
        for (request, rest) in [
            (
                RuntimePageRequest::first(50, Some(OLD_CURSOR.into())),
                &expected[5..],
            ),
            (
                RuntimePageRequest::last(50, Some(OLD_CURSOR.into())),
                &expected[..4],
            ),
        ] {
            assert_eq!(events.page(db, &order, request).await.0, rest);
        }
        owned.finish();
    }
}

/// `NOT NULL` metadata over a column that accepts `NULL` is a schema mismatch
/// that validation reports. Keyset reads require that it is corrected.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn a_null_in_a_declared_not_null_column_is_reported_by_validation() {
    let owned = Owned::start().await;
    let db = &owned.db;
    create_table(db, "NULL").await;
    execute(
        db,
        "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES \
         ('a', 1, 1, 'l', NULL), ('b', 1, 2, 'l', NULL), ('c', 1, NULL, 'l', NULL)",
    )
    .await;
    let report = db
        .schema()
        .validate_against_entities(&[KeysetEvent::metadata()])
        .await
        .unwrap();
    assert!(
        report.diagnostics.iter().any(|diagnostic| {
            diagnostic.kind == SchemaDiagnosticKind::NullabilityMismatch
                && diagnostic.column.as_deref() == Some("occurred_at")
                && diagnostic.severity == SchemaDiagnosticSeverity::Error
        }),
        "{report:?}"
    );
    // A page that reaches the row fails on PostgreSQL and SQL Server. SQLite
    // decodes the NULL as the type's zero value, so only validation reports it.
    #[cfg(not(feature = "sqlite"))]
    KeysetEvent::keyset_page(db, event_filter(), Default::default())
        .await
        .unwrap_err();
    owned.finish();
}
