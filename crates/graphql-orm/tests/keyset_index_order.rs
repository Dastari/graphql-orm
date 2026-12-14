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
    KeysetAscendingEvent,
    "KeysetAscendingEvents",
    "occurred asc, id asc"
);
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
schema_roots! { backend: "sqlite", query_custom_ops: [], entities: [KeysetEvent, KeysetAscendingEvent, KeysetMixedEvent, KeysetHost] }
#[cfg(feature = "postgres")]
schema_roots! { backend: "postgres", query_custom_ops: [], entities: [KeysetEvent, KeysetAscendingEvent, KeysetMixedEvent, KeysetHost] }
#[cfg(feature = "_mssql")]
schema_roots! { backend: "mssql", schema_policy: "external_writable", query_custom_ops: [], entities: [KeysetEvent, KeysetAscendingEvent, KeysetMixedEvent, KeysetHost] }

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
                            let resumed = position.is_some();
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
                            let (next, previous) = (
                                page.page_info.has_next_page,
                                page.page_info.has_previous_page,
                            );
                            assert_eq!(if backward { next } else { previous }, resumed);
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

/// Rows can disappear between two pages, the cursor's own row included.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn pages_stay_exact_when_rows_are_deleted_between_them() {
    let owned = Owned::start().await;
    let db = &owned.db;
    let mut seeded = false;
    for order in [
        vec![desc("occurred"), desc("id")],
        vec![asc("occurred"), asc("id")],
        vec![asc("label"), desc("occurred"), asc("id")],
        vec![asc("priority"), desc("occurred"), asc("id")],
    ] {
        for size in [1, 2, 5, 11] {
            for backward in [false, true] {
                for delete_rest in [false, true] {
                    if seeded {
                        execute(db, "DROP TABLE keyset_events").await;
                    }
                    seed_small(db).await;
                    seeded = true;
                    let mut position: Option<String> = None;
                    for step in 0.. {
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
                        let page =
                            page::<KeysetEvent, _>(db, &event_filter(), Some(&order), input).await;
                        let ids: Vec<_> = page.edges.iter().map(|e| e.node.id.clone()).collect();
                        let values = position
                            .as_deref()
                            .map(|cursor| cursor_values(cursor, order.len()));
                        // The page with its look-ahead row, and the whole order.
                        let mut expected = reference_ids(
                            db,
                            &order,
                            values.as_deref().map(|values| (values, backward)),
                            backward,
                            size + 1,
                        )
                        .await;
                        let more = expected.len() as i64 > size;
                        if more && backward {
                            expected.remove(0);
                        } else if more {
                            expected.pop();
                        }
                        let context = format!(
                            "{order:?}, size {size}, backward {backward}, \
                             delete_rest {delete_rest}, step {step}"
                        );
                        assert_eq!(ids, expected, "{context}");
                        let all = reference_ids(db, &order, None, false, 100).await;
                        // Rows on the side the traversal came from: those outside
                        // the page, or at and behind the cursor of an empty one.
                        let behind = if let (Some(first), Some(last)) = (ids.first(), ids.last()) {
                            if backward {
                                all.last() != Some(last)
                            } else {
                                all.first() != Some(first)
                            }
                        } else {
                            !all.is_empty()
                        };
                        let flags = (
                            page.page_info.has_next_page,
                            page.page_info.has_previous_page,
                        );
                        assert_eq!(
                            flags,
                            if backward {
                                (behind, more)
                            } else {
                                (more, behind)
                            },
                            "{context}"
                        );
                        position = if backward {
                            page.page_info.start_cursor
                        } else {
                            page.page_info.end_cursor
                        };
                        let Some(cursor) = &position else { break };
                        // Delete the next row or everything that is left, and the
                        // cursor's own row on every other page. When everything
                        // goes after the first page, its row stays: it is then all
                        // that an empty page has behind it.
                        let values = cursor_values(cursor, order.len());
                        let mut gone =
                            reference_ids(db, &order, Some((&values, backward)), backward, 100)
                                .await;
                        if backward {
                            gone.reverse();
                        }
                        gone.truncate(if delete_rest { 100 } else { 1 });
                        if (step % 2 == 0) != delete_rest {
                            gone.extend(if backward { ids.first() } else { ids.last() }.cloned());
                        }
                        for id in gone {
                            execute(db, &format!("DELETE FROM keyset_events WHERE id = '{id}'"))
                                .await;
                        }
                    }
                }
            }
        }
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

/// Hides the rows whose id starts with `hides`, if any, with a row callback.
/// No statement carries that.
#[derive(Default)]
struct CallbackPolicy {
    hides: Option<&'static str>,
    /// Runs once, before the first answer: after the page statement of a read
    /// and before its next one.
    meanwhile: Mutex<Option<&'static str>>,
}

impl CallbackPolicy {
    fn hiding(prefix: &'static str) -> Self {
        Self {
            hides: Some(prefix),
            ..Default::default()
        }
    }
}

impl RowPolicy for CallbackPolicy {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async { Ok(ReadVisibility::CallbackOnly) })
    }

    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let row = row.downcast_ref::<KeysetEvent>().unwrap();
        let meanwhile = self.meanwhile.lock().unwrap().take();
        Box::pin(async move {
            if let Some(sql) = meanwhile {
                execute(db, sql).await;
            }
            Ok(!self.hides.is_some_and(|prefix| row.id.starts_with(prefix)))
        })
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

/// `sql` with its numbered placeholders replaced by `?`: the bound on the first
/// order column repeats one bind, which renumbers every later placeholder.
fn without_bind_numbers(sql: &str) -> String {
    let mut text = String::new();
    let mut rest = sql;
    let mark = match DIALECT {
        DatabaseBackend::Postgres => "$",
        DatabaseBackend::Mssql => "@P",
        _ => return sql.to_string(),
    };
    while let Some((before, after)) = rest.split_once(mark) {
        text.push_str(before);
        text.push('?');
        rest = after.trim_start_matches(|digit: char| digit.is_ascii_digit());
    }
    text.push_str(rest);
    text
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn statements_differ_only_in_the_order_and_the_cursor_predicate() {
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
    for (order, marked) in [
        (
            vec![desc("occurred"), desc("id")],
            vec![desc("occurred").not_null(), desc("id").not_null()],
        ),
        (
            vec![asc("priority"), desc("occurred"), asc("id")],
            vec![
                asc("priority"),
                desc("occurred").not_null(),
                asc("id").not_null(),
            ],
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

            // Replace the order and the cursor predicate of the conservative
            // statement. Everything else, both filters included, is the same.
            let order_sql = |order: &[KeysetOrderColumn]| {
                order
                    .iter()
                    .map(|part| if backward { part.reversed() } else { *part }.order_sql())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut expected = without_bind_numbers(
                &conservative.replace(&order_sql(&order), &order_sql(&marked)),
            );
            if let Some(values) = &values {
                let predicate = |order: &[KeysetOrderColumn]| {
                    let render = if backward {
                        graphql_orm::graphql::orm::render_keyset_before
                    } else {
                        graphql_orm::graphql::orm::render_keyset_after
                    };
                    without_bind_numbers(&render(DIALECT, order, values, 1).unwrap().0)
                };
                assert!(expected.contains(&predicate(&order)), "{expected}");
                expected = expected.replace(&predicate(&order), &predicate(&marked));
            }
            assert_eq!(without_bind_numbers(&rendered), expected);
        }
    }
    owned.finish();
}

/// Nothing precedes a page that starts the order, so such a page runs no probe
/// for it. Only a page with a cursor does.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn a_page_without_a_cursor_does_not_look_before_itself() {
    let owned = Owned::start().await;
    seed_small(&owned.db).await;
    // Rows that scope 1 must not see are the first and the last in every order.
    execute(
        &owned.db,
        "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES \
         ('a', 2, -9, 'a', -9), ('z', 2, 999, 'z', 999)",
    )
    .await;
    let capture = Capture::default();
    let db = owned.db.clone().with_read_query_observer(capture.clone());
    let mut restricted = db.clone();
    restricted.set_row_policy(ScopePolicy);
    let nothing = KeysetEventWhereInput {
        scope: Some(IntFilter {
            eq: Some(3),
            ..Default::default()
        }),
        ..Default::default()
    };
    let everything = KeysetEventWhereInput::default;
    let input = |backward: bool, size: i64, cursor: Option<String>| {
        if backward {
            KeysetConnectionInput {
                last: Some(size),
                before: cursor,
                ..Default::default()
            }
        } else {
            KeysetConnectionInput {
                first: Some(size),
                after: cursor,
                ..Default::default()
            }
        }
    };
    // The flags in the direction of travel and against it.
    let flags = |page: &Connection<KeysetEvent>, backward: bool| {
        let info = &page.page_info;
        if backward {
            (info.has_previous_page, info.has_next_page)
        } else {
            (info.has_next_page, info.has_previous_page)
        }
    };
    for order in [
        None,
        Some(vec![asc("occurred")]),
        Some(vec![desc("label"), asc("occurred")]),
        Some(vec![asc("priority"), desc("occurred")]),
    ] {
        for backward in [false, true] {
            for (db, filter, name) in [
                (&db, event_filter(), "filter"),
                (&restricted, everything(), "policy"),
            ] {
                let context = format!("{order:?}, {name}, backward {backward}");
                let order = order.as_deref();
                for size in [5, 24, 25] {
                    capture.take();
                    let first =
                        page::<KeysetEvent, _>(db, &filter, order, input(backward, size, None))
                            .await;
                    assert_eq!(first.edges.len() as i64, size.min(24), "{context}");
                    assert!(first.edges.iter().all(|edge| edge.node.scope == 1));
                    assert_eq!(flags(&first, backward), (size < 24, false), "{context}");
                    assert_eq!(capture.take().len(), 1, "{context}");

                    let cursor = if backward {
                        first.page_info.start_cursor
                    } else {
                        first.page_info.end_cursor
                    };
                    let next =
                        page::<KeysetEvent, _>(db, &filter, order, input(backward, 5, cursor))
                            .await;
                    assert_eq!(next.edges.is_empty(), size >= 24, "{context}");
                    assert_eq!(flags(&next, backward), (size < 24, true), "{context}");
                    // An empty page also ends the traversal, which can add a
                    // search for a misplaced NULL.
                    assert!(capture.take().len() >= 2, "{context}");
                }
            }
            let empty =
                page::<KeysetEvent, _>(&db, &nothing, order.as_deref(), input(backward, 5, None))
                    .await;
            assert!(empty.edges.is_empty());
            assert_eq!(flags(&empty, backward), (false, false));
            assert_eq!(capture.take().len(), 1);
        }
    }

    // A callback that hides the first row fails the read, as it always did.
    for backward in [false, true] {
        let mut hiding = db.clone();
        // The first and the last row of scope 1 in the configured order.
        hiding.set_row_policy(CallbackPolicy::hiding(if backward { "e22" } else { "e01" }));
        capture.take();
        let refused = EntityQuery::<KeysetEvent>::new()
            .filter(&event_filter())
            .fetch_authorized_keyset_connection(&hiding, None, None, input(backward, 5, None))
            .await;
        assert_eq!(refused.unwrap_err().message, "forbidden");
        assert_eq!(capture.take().len(), 1);
    }

    // A row that arrives before the page after its statement ran is not part of
    // this read, whether or not the caller may see it.
    for backward in [false, true] {
        for hides in [None, Some("new")] {
            let mut busy = db.clone();
            busy.set_row_policy(CallbackPolicy {
                hides,
                meanwhile: Mutex::new(Some(if backward {
                    "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                     VALUES ('new', 1, -99, 'l', NULL)"
                } else {
                    "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                     VALUES ('new', 1, 9999, 'l', NULL)"
                })),
            });
            let first =
                page::<KeysetEvent, _>(&busy, &event_filter(), None, input(backward, 5, None))
                    .await;
            assert_eq!(flags(&first, backward), (true, false), "hides {hides:?}");
            // Every statement that runs later sees it.
            let ids = page::<KeysetEvent, _>(&db, &event_filter(), None, input(backward, 1, None))
                .await
                .edges;
            assert_eq!(ids[0].node.id, "new");
            execute(&db, "DELETE FROM keyset_events WHERE id = 'new'").await;
        }
    }

    // PostgreSQL pads this text and compares the padded value that a row decodes
    // to as greater than the stored one, so a probe would find the page's own row.
    execute(&db, "DROP TABLE keyset_events").await;
    execute(
        &db,
        "CREATE TABLE keyset_events (id CHAR(8) NOT NULL PRIMARY KEY, scope BIGINT NOT NULL, \
         occurred_at BIGINT NOT NULL, label CHAR(8) NOT NULL, priority BIGINT NULL)",
    )
    .await;
    execute(
        &db,
        "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES \
         ('a', 1, 1, 'l', NULL), ('b', 1, 2, 'm', NULL), ('d', 1, 2, 'n', NULL)",
    )
    .await;
    for order in [vec![asc("label")], vec![desc("label")]] {
        for backward in [false, true] {
            let first = page::<KeysetEvent, _>(
                &db,
                &event_filter(),
                Some(&order),
                input(backward, 2, None),
            )
            .await;
            assert_eq!(flags(&first, backward), (true, false), "{order:?}");
        }
    }
    owned.finish();
}

/// A page with a cursor only asks whether a row lies behind it. It looks outward
/// from the page, where one normally is, and reads no column. Only a row callback
/// needs one fixed row to judge: the first in the page's own order.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn a_page_with_a_cursor_asks_only_whether_a_row_is_behind_it() {
    // Like a string column, but with a value that no read can decode.
    let unreadable = if cfg!(feature = "sqlite") {
        "CAST(X'FF' AS TEXT)"
    } else {
        "NULL"
    };
    let text = if cfg!(feature = "_mssql") {
        "NVARCHAR(40)"
    } else {
        "VARCHAR(40)"
    };
    let owned = Owned::start().await;
    let capture = Capture::default();
    let db = owned.db.clone().with_read_query_observer(capture.clone());
    let mut restricted = db.clone();
    restricted.set_row_policy(ScopePolicy);
    let mut judged = db.clone();
    judged.set_row_policy(CallbackPolicy::default());
    let order = [desc("occurred"), desc("id")];

    for backward in [false, true] {
        let input = |size: i64, cursor: Option<String>| {
            if backward {
                KeysetConnectionInput {
                    last: Some(size),
                    before: cursor,
                    ..Default::default()
                }
            } else {
                KeysetConnectionInput {
                    first: Some(size),
                    after: cursor,
                    ..Default::default()
                }
            }
        };
        let read = async |db: &Database, filter: KeysetEventWhereInput, input| {
            EntityQuery::<KeysetEvent>::new()
                .filter(&filter)
                .fetch_authorized_keyset_connection_with_order(
                    db,
                    None,
                    None,
                    input,
                    Some(order.to_vec()),
                )
                .await
        };
        // Whether a row is behind the page, in the direction it came from.
        let behind = |page: &Connection<KeysetEvent>| {
            if backward {
                page.page_info.has_next_page
            } else {
                page.page_info.has_previous_page
            }
        };
        execute(
            &db,
            &format!(
                "CREATE TABLE keyset_events (id {text} NOT NULL PRIMARY KEY, \
                 scope BIGINT NOT NULL, occurred_at BIGINT NOT NULL, label {text} NULL, \
                 priority BIGINT NULL)"
            ),
        )
        .await;
        execute(
            &db,
            "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES \
             ('a', 1, 1, 'l', NULL), ('b', 1, 2, 'l', NULL), ('c', 1, 3, 'l', NULL), \
             ('d', 1, 4, 'l', NULL), ('e', 1, 5, 'l', NULL), ('f', 1, 6, 'l', NULL)",
        )
        .await;
        let everything = KeysetEventWhereInput::default;
        let edge = |page: Connection<KeysetEvent>| {
            if backward {
                page.page_info.start_cursor
            } else {
                page.page_info.end_cursor
            }
        };
        // A cursor belongs to its filter.
        let filtered = edge(read(&db, event_filter(), input(2, None)).await.unwrap());
        let unfiltered = edge(read(&db, everything(), input(2, None)).await.unwrap());

        let columns = |sql: &str| sql.contains(column("label"));
        for (db, (filter, start), callback, name) in [
            (&db, (event_filter(), &filtered), false, "no policy"),
            (
                &restricted,
                (everything(), &unfiltered),
                false,
                "SQL policy",
            ),
            (&judged, (event_filter(), &filtered), true, "callback"),
        ] {
            // With rows, and with none: the second probe includes the cursor's row.
            for size in [2, 4] {
                let mut cursor = start.clone();
                if size == 4 {
                    cursor = edge(read(db, filter.clone(), input(size, cursor)).await.unwrap());
                }
                capture.take();
                let page = read(db, filter.clone(), input(2, cursor)).await.unwrap();
                assert_eq!(page.edges.len(), if size == 4 { 0 } else { 2 });
                assert!(behind(&page), "{name}");
                let statements = capture.take();
                // The probe comes last: it finds a row, so no search follows it.
                let probe = statements.last().unwrap();
                let ordered = |order: [KeysetOrderColumn; 2]| {
                    let order = order.map(|part| part.not_null().order_sql()).join(", ");
                    let limit = if cfg!(feature = "_mssql") {
                        "OFFSET"
                    } else {
                        "LIMIT"
                    };
                    // The whole clause: a key column after it would cost a sort.
                    probe.contains(&format!(" ORDER BY {order} {limit} "))
                };
                if callback {
                    assert!(ordered(order), "{probe}");
                    assert!(columns(probe), "{probe}");
                } else {
                    // A forward page looks back, a backward page ahead.
                    let outward = if backward {
                        order
                    } else {
                        [asc("occurred"), asc("id")]
                    };
                    assert!(ordered(outward), "{probe}");
                    assert!(probe.starts_with("SELECT 1 AS found FROM "), "{probe}");
                    assert!(!columns(probe), "{probe}");
                }
                // A search for a misplaced NULL reads no column and has no order.
                for sql in &statements[1..statements.len() - 1] {
                    assert!(sql.starts_with("SELECT 1 AS found FROM "), "{sql}");
                    // SQL Server requires the clause for `FETCH`; this one has no order.
                    let sql = sql.replace(" ORDER BY (SELECT 1) OFFSET", " OFFSET");
                    assert!(!sql.contains("ORDER BY"), "{sql}");
                }
            }
        }

        // The generated GraphQL root takes the same path. It pages forward only.
        if !backward {
            let schema = schema_builder(restricted.clone())
                .data(restricted.clone())
                .finish();
            capture.take();
            let response = schema
                .execute(format!(
                    "{{ keysetEventsKeyset(page: {{limit: 2, after: \"{}\"}}) \
                       {{ edges {{ node {{ id }} }} pageInfo {{ hasPreviousPage }} }} }}",
                    KeysetEvent::keyset_page(
                        &restricted,
                        everything(),
                        KeysetPageInput {
                            limit: Some(2),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap()
                    .page_info
                    .end_cursor
                    .unwrap()
                ))
                .await;
            assert!(response.errors.is_empty(), "{:?}", response.errors);
            let data = response.data.into_json().unwrap();
            assert_eq!(
                data["keysetEventsKeyset"]["pageInfo"]["hasPreviousPage"],
                true
            );
            let probe = capture.take().pop().unwrap();
            assert!(probe.starts_with("SELECT 1 AS found FROM "), "{probe}");
        }

        // A row that does not decode, the farthest behind the page, does not fail
        // it. With a callback the probe decodes the first such row in order: this
        // one for a forward page, the nearest one for a backward page.
        let far = if backward { -9 } else { 99 };
        execute(
            &db,
            &format!(
                "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                 VALUES ('u', 1, {far}, {unreadable}, NULL)"
            ),
        )
        .await;
        for (db, filter, cursor) in [
            (&db, event_filter(), &filtered),
            (&restricted, everything(), &unfiltered),
        ] {
            let page = read(db, filter, input(2, cursor.clone())).await.unwrap();
            assert_eq!(page.edges.len(), 2);
            assert!(behind(&page));
        }
        let judged_page = read(&judged, event_filter(), input(2, filtered.clone())).await;
        assert_eq!(judged_page.is_err(), !backward);
        // The row is not hidden either: a page that reaches it fails.
        assert!(read(&db, event_filter(), input(2, None)).await.is_err());

        // Nothing but rows that the caller may not see is behind the page.
        let gone = if backward { "('a', 'b')" } else { "('e', 'f')" };
        execute(
            &db,
            &format!("DELETE FROM keyset_events WHERE id = 'u' OR id IN {gone}"),
        )
        .await;
        execute(
            &db,
            &format!(
                "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                 VALUES ('v', 2, {far}, 'l', NULL), ('w', 2, {far}, {unreadable}, NULL)"
            ),
        )
        .await;
        for (db, filter, cursor, name) in [
            (&db, event_filter(), &filtered, "filter"),
            (&restricted, everything(), &unfiltered, "SQL policy"),
            (&judged, event_filter(), &filtered, "callback"),
        ] {
            let page = read(db, filter, input(2, cursor.clone())).await.unwrap();
            assert_eq!(page.edges.len(), 2, "{name}");
            assert!(!behind(&page), "{name}");
        }
        // Without the policy and the filter they are what the probe finds.
        let page = read(&db, everything(), input(2, unfiltered)).await.unwrap();
        assert!(behind(&page));
        execute(&db, "DROP TABLE keyset_events").await;
    }
    owned.finish();
}

/// The existence reads carry the database authorization context: row-level
/// security decides what they find.
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires a disposable database container"]
async fn existence_reads_apply_row_level_security() {
    let owned = Owned::start().await;
    seed_drifted(&owned.db).await;
    for sql in [
        // One row of scope 2 before every row of scope 1. Its last row holds NULL.
        "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
         VALUES ('0', 2, -9, 'l', NULL)",
        "CREATE ROLE keyset_reader NOLOGIN NOSUPERUSER NOBYPASSRLS",
        "GRANT SELECT ON keyset_events TO keyset_reader",
        "ALTER TABLE keyset_events ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY keyset_scope ON keyset_events FOR SELECT TO keyset_reader \
         USING (scope::text = current_setting('app.tenant_id', true))",
    ] {
        execute(&owned.db, sql).await;
    }
    let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                graphql_orm::sqlx::Executor::execute(connection, "SET ROLE keyset_reader").await?;
                Ok(())
            })
        })
        .connect(&owned.owner.url)
        .await
        .unwrap();
    let reader = Database::new(pool.clone());
    let auth = DbAuthContext::from_parts("reader", vec![], vec![], Some("1".into()));
    let read = async |size: i64, after: Option<String>| {
        EntityQuery::<KeysetEvent>::new()
            .fetch_authorized_keyset_connection_with_order(
                &reader,
                None,
                Some(&auth),
                KeysetConnectionInput {
                    first: Some(size),
                    after,
                    ..Default::default()
                },
                Some(vec![asc("occurred")]),
            )
            .await
    };
    let first = read(1, None).await.unwrap();
    assert_eq!(first.edges[0].node.id, "a");
    let cursor = first.page_info.end_cursor;
    let second = read(1, cursor.clone()).await.unwrap();
    assert!(second.page_info.has_previous_page);
    // To the end: the NULL that the role may not see does not fail the page.
    let rest = read(10, cursor.clone()).await.unwrap();
    assert_eq!(rest.edges.len(), 5);
    assert!(rest.page_info.has_previous_page && !rest.page_info.has_next_page);

    // Only the hidden row is left before the page.
    execute(&owned.db, "DELETE FROM keyset_events WHERE id = 'a'").await;
    let rest = read(10, cursor.clone()).await.unwrap();
    assert_eq!(rest.edges.len(), 5);
    assert!(!rest.page_info.has_previous_page);

    // A NULL that the role may see still fails the page that ends without it.
    execute(&owned.db, DRIFTED_ROW).await;
    assert!(read(10, cursor).await.is_err());
    pool.close().await;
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
    /// Whether the index search starts at the cursor's first order value.
    seeks: bool,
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
        seeks: text.contains("(scope=? AND occurred_at"),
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
        seeks: text.contains("AND (occurred_at"),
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
        seeks: text.contains("ScanType=\"LE\"") || text.contains("ScanType=\"GE\""),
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

    // A page deep in the scope starts at its position. It does not step over the
    // 210 rows before it, in either direction.
    let mut skipped = first.clone();
    for _ in 0..2 {
        skipped = KeysetEvent::keyset_page(
            &db,
            event_filter(),
            KeysetPageInput {
                limit: Some(100),
                after: skipped.page_info.end_cursor,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let last = skipped.edges.last().unwrap();
    let (occurred, id) = (
        SqlValue::Int(last.node.occurred),
        SqlValue::String(last.node.id.clone()),
    );
    let binds = [
        scope.clone(),
        occurred.clone(),
        occurred.clone(),
        occurred,
        id,
    ];
    for backward in [false, true] {
        capture.take();
        let cursor = skipped.page_info.end_cursor.clone();
        let page = KeysetEvent::keyset_connection_page(
            &db,
            event_filter(),
            if backward {
                KeysetConnectionInput {
                    last: Some(10),
                    before: cursor,
                    ..Default::default()
                }
            } else {
                KeysetConnectionInput {
                    first: Some(10),
                    after: cursor,
                    ..Default::default()
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(page.edges.len(), 10);
        let statements = capture.take();
        // The page and the probe for rows on its other side, and no other read:
        // the look-ahead row shows that the traversal has not ended.
        assert_eq!(statements.len(), 2, "{statements:?}");
        let deep = plan(&db, &statements[0], &binds).await;
        assert!(
            !deep.sorts && deep.uses_index && deep.seeks,
            "backward {backward}: {deep:?}"
        );
        // Three rows tie on each value: up to three to step over, then the page
        // and its look-ahead row.
        #[cfg(feature = "postgres")]
        assert!(deep.read.unwrap() <= 14, "backward {backward}: {deep:?}");
        #[cfg(feature = "_mssql")]
        assert!(deep.read.unwrap() <= 50, "backward {backward}: {deep:?}");

        // The probe starts at the edge next to the cursor.
        let edge = if backward {
            page.edges.last()
        } else {
            page.edges.first()
        };
        let edge = &edge.unwrap().node;
        let (occurred, id) = (
            SqlValue::Int(edge.occurred),
            SqlValue::String(edge.id.clone()),
        );
        let binds = [
            scope.clone(),
            occurred.clone(),
            occurred.clone(),
            occurred,
            id,
        ];
        let probe = plan(&db, &statements[1], &binds).await;
        assert!(
            probe.uses_index && probe.seeks,
            "backward {backward}: {probe:?}"
        );
        #[cfg(feature = "postgres")]
        assert!(probe.read.unwrap() <= 3, "backward {backward}: {probe:?}");
        #[cfg(feature = "_mssql")]
        assert!(probe.read.unwrap() <= 20, "backward {backward}: {probe:?}");
    }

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
        CollectionId, FieldId, RelationCardinality, RelationId, RelationKeyPair, RuntimeCollection,
        RuntimeCollectionHandle, RuntimeConnection, RuntimeField, RuntimeFieldHandle,
        RuntimeNullPlacement, RuntimeOrder, RuntimeOrderDirection, RuntimeOrderInput,
        RuntimeOrderTerm, RuntimePageRequest, RuntimeQueryErrorCode, RuntimeQueryLimits,
        RuntimeRelation, RuntimeRelationErrorCode, RuntimeRelationLimits, RuntimeRelationSelection,
        RuntimeRelationValue, RuntimeScalarOperator, RuntimeSchema, RuntimeValue, RuntimeValueKind,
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
            Self::build(false)
        }

        /// `related` adds a parent collection with a to-many relation to the
        /// events. It changes the schema fingerprint that cursors carry.
        fn build(related: bool) -> Self {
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
            let mut collections = vec![RuntimeCollection {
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
            }];
            if related {
                let mut scopes = collections[0].clone();
                let key = FieldId::new("scope_id").unwrap();
                scopes.id = CollectionId::new("scopes").unwrap();
                scopes.api_type_name = "Scope".to_string();
                scopes.api_plural_name = "Scopes".to_string();
                scopes.physical_table = "keyset_scopes".to_string();
                scopes.primary_key = vec![key.clone()];
                scopes.fields = vec![field(
                    "scope_id",
                    "scope_id",
                    RuntimeValueKind::Integer,
                    false,
                )];
                scopes.default_order[0].field = key.clone();
                scopes.relations = vec![RuntimeRelation {
                    description: None,
                    classification: None,
                    export: None,
                    id: RelationId::new("scope_events").unwrap(),
                    api_name: "scopeEvents".to_string(),
                    target: CollectionId::new("events").unwrap(),
                    key_pairs: vec![RelationKeyPair {
                        source: key,
                        target: FieldId::new("scope").unwrap(),
                    }],
                    cardinality: RelationCardinality::Many,
                    enforce_foreign_key: false,
                    on_delete: None,
                    join: None,
                }];
                collections.push(scopes);
            }
            let schema = RuntimeSchema {
                repository_only: false,
                format_version: 1,
                collections,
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
            self.try_page(db, order, page).await.unwrap()
        }

        async fn try_page(
            &self,
            db: &Database,
            order: &RuntimeOrder,
            page: RuntimePageRequest,
        ) -> Result<RuntimePage, RuntimeQueryErrorCode> {
            let limits = RuntimeQueryLimits::default();
            let (backward, resumed) = direction(&page);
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
            let page = db
                .execute_runtime_read(&request, None)
                .await
                .map_err(|error| error.code())?;
            Ok(self.summary(page, backward, resumed))
        }

        fn summary(&self, page: RuntimeConnection, backward: bool, resumed: bool) -> RuntimePage {
            let id = self.field("id");
            // Against the direction of travel, the cursor alone decides.
            let info = &page.page_info;
            assert_eq!(
                if backward {
                    info.has_next_page
                } else {
                    info.has_previous_page
                },
                resumed
            );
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

        /// The same page through the relation of scope 1, with every other scope
        /// of the parent page read along.
        async fn try_related(
            &self,
            db: &Database,
            order: &RuntimeOrder,
            page: RuntimePageRequest,
        ) -> Result<RuntimePage, RuntimeRelationErrorCode> {
            let limits = RuntimeQueryLimits::default();
            let (backward, resumed) = direction(&page);
            let scopes = self
                .schema
                .resolve_collection(&CollectionId::new("scopes").unwrap())
                .unwrap();
            let relation = self
                .schema
                .resolve_relation(&scopes, &RelationId::new("scope_events").unwrap())
                .unwrap();
            let key = self
                .schema
                .resolve_field(&scopes, &FieldId::new("scope_id").unwrap())
                .unwrap();
            let only_first = self
                .schema
                .runtime_compare(
                    &scopes,
                    &key,
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::Integer(1),
                    limits,
                )
                .unwrap();
            let request = self
                .schema
                .runtime_read_request_with_relation_keys(
                    &scopes,
                    &self.schema.resolve_projection(&scopes, &[key]).unwrap(),
                    Some(only_first),
                    self.schema.runtime_order(&scopes, None, limits).unwrap(),
                    RuntimePageRequest::first(5, None),
                    false,
                    std::slice::from_ref(&relation),
                    limits,
                )
                .unwrap();
            let parents = db
                .execute_runtime_anchored_read(&request, None)
                .await
                .unwrap()
                .relation_parents(&relation)
                .unwrap();
            assert_eq!(parents.len(), 1);
            let batch = self
                .schema
                .runtime_relation_batch_request(
                    &relation,
                    parents,
                    &self
                        .schema
                        .resolve_projection(&self.collection, &[self.field("id")])
                        .unwrap(),
                    None,
                    order.clone(),
                    RuntimeRelationSelection::ToMany {
                        pages: vec![page],
                        include_count: false,
                    },
                    RuntimeRelationLimits::default(),
                )
                .unwrap();
            let mut batch = db
                .execute_runtime_relation_batch(&batch, None)
                .await
                .map_err(|error| error.code())?;
            let RuntimeRelationValue::ToMany(page) = batch.results.remove(0).value else {
                panic!("a to-many relation");
            };
            Ok(self.summary(page, backward, resumed))
        }

        /// Every id of a traversal, or `None` when one of its pages failed.
        async fn traverse(
            &self,
            db: &Database,
            order: &RuntimeOrder,
            size: i64,
            backward: bool,
            related: bool,
        ) -> Option<Vec<String>> {
            let mut seen = Vec::new();
            let mut position = None;
            for _ in 0..50 {
                let request = if backward {
                    RuntimePageRequest::last(size, position)
                } else {
                    RuntimePageRequest::first(size, position)
                };
                let (ids, start, end, more) = if related {
                    match self.try_related(db, order, request).await {
                        Ok(page) => page,
                        Err(code) => {
                            assert_eq!(code, RuntimeRelationErrorCode::Decode);
                            return None;
                        }
                    }
                } else {
                    match self.try_page(db, order, request).await {
                        Ok(page) => page,
                        Err(code) => {
                            assert_eq!(code, RuntimeQueryErrorCode::Decode);
                            return None;
                        }
                    }
                };
                if backward {
                    seen.splice(0..0, ids);
                    position = start;
                } else {
                    seen.extend(ids);
                    position = end;
                }
                if !more {
                    return Some(seen);
                }
            }
            panic!("the traversal does not end: {seen:?}");
        }
    }

    type RuntimePage = (Vec<String>, Option<String>, Option<String>, bool);

    /// Whether a request runs backward and whether it has a cursor.
    fn direction(page: &RuntimePageRequest) -> (bool, bool) {
        match page {
            RuntimePageRequest::First { after, .. } => (false, after.is_some()),
            RuntimePageRequest::Last { before, .. } => (true, before.is_some()),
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
        execute(
            db,
            "CREATE TABLE keyset_scopes (scope_id BIGINT NOT NULL PRIMARY KEY)",
        )
        .await;
        execute(db, "INSERT INTO keyset_scopes (scope_id) VALUES (1), (2)").await;
        let events = Events::new();
        let scopes = Events::build(true);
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
                    if size <= 8 || size >= 23 {
                        assert_eq!(
                            scopes
                                .traverse(db, &scopes.order(&terms), size, backward, true)
                                .await
                                .as_ref(),
                            Some(&expected),
                            "related, size {size}, backward {backward}, {terms:?}"
                        );
                    }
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

    #[tokio::test]
    #[cfg_attr(
        not(feature = "sqlite"),
        ignore = "requires a disposable database container"
    )]
    async fn runtime_traversals_never_pass_over_a_drifted_null() {
        let owned = Owned::start().await;
        let db = &owned.db;
        seed_drifted(db).await;
        execute(
            db,
            "CREATE TABLE keyset_scopes (scope_id BIGINT NOT NULL PRIMARY KEY)",
        )
        .await;
        execute(db, "INSERT INTO keyset_scopes (scope_id) VALUES (1), (2)").await;
        let events = Events::build(true);
        for drifted in [false, true] {
            if drifted {
                execute(db, DRIFTED_ROW).await;
            }
            for terms in [
                vec![("occurred", asc("occurred"))],
                vec![("occurred", desc("occurred"))],
                vec![("label", asc("label")), ("occurred", asc("occurred"))],
                vec![("label", asc("label")), ("occurred", desc("occurred"))],
                vec![("priority", asc("priority")), ("occurred", asc("occurred"))],
                vec![
                    ("priority", asc("priority")),
                    ("occurred", desc("occurred")),
                ],
            ] {
                let order = events.order(&terms);
                for size in [1, 2, 3] {
                    for backward in [false, true] {
                        for related in [false, true] {
                            assert_not_silent(
                                events.traverse(db, &order, size, backward, related).await,
                                drifted,
                                &format!(
                                    "{terms:?}, size {size}, backward {backward}, related {related}"
                                ),
                            );
                        }
                    }
                }
            }
        }
        owned.finish();
    }

    /// A page that ends a traversal in text order also looks for a misplaced
    /// `NULL`. PostgreSQL 17 drops that search for a `NOT NULL` column when it
    /// names the column alone, without the collation of the order.
    #[cfg(feature = "postgres")]
    #[tokio::test]
    #[ignore = "requires a disposable database container"]
    async fn the_last_page_in_text_order_does_not_scan_for_a_null() {
        use graphql_orm::sqlx::Row;
        let owned = Owned::start().await;
        // One connection, so that it holds every statement the reads prepared.
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&owned.owner.url)
            .await
            .unwrap();
        let db = Database::new(pool.clone());
        // No index on the label; the key has its own.
        create_table(&db, "NOT NULL").await;
        execute(
            &db,
            "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
             SELECT 'e' || lpad(n::text, 4, '0'), CASE WHEN n <= 30 THEN 1 ELSE 2 END, n, \
             'l' || lpad(n::text, 4, '0'), NULL FROM generate_series(1, 2000) AS n",
        )
        .await;
        execute(
            &db,
            "CREATE TABLE keyset_scopes (scope_id BIGINT NOT NULL PRIMARY KEY)",
        )
        .await;
        execute(&db, "INSERT INTO keyset_scopes (scope_id) VALUES (1), (2)").await;
        execute(&db, "VACUUM ANALYZE keyset_events").await;
        let events = Events::build(true);
        let orders = [
            vec![("label", asc("label")), ("id", asc("id"))],
            vec![("id", asc("id"))],
        ];
        let mut reads_the_table = Vec::new();
        for related in [false, true] {
            for terms in &orders {
                let order = events.order(terms);
                let context = format!("{terms:?}, related {related}");
                // A new connection has prepared nothing yet.
                pool.acquire().await.unwrap().close().await.unwrap();
                assert_eq!(
                    events
                        .traverse(&db, &order, 20, false, related)
                        .await
                        .unwrap()
                        .len(),
                    30
                );
                let rows = graphql_orm::sqlx::raw_sql(
                    "SELECT statement FROM pg_prepared_statements \
                     WHERE statement LIKE 'SELECT 1 AS unreached%'",
                )
                .fetch_all(&pool)
                .await
                .unwrap();
                assert_eq!(rows.len(), 1, "{context}");
                let sql: String = rows[0].get(0);
                let plan = plan(&db, &sql, &[SqlValue::Int(1)]).await;
                if plan.text.contains("Relation Name") {
                    reads_the_table.push(format!("{context}: {plan:?}"));
                }
            }
        }

        assert!(reads_the_table.is_empty(), "{reads_the_table:#?}");

        // Where the live column accepts it, the search still finds the `NULL`, and
        // only in the rows that the read selects.
        execute(
            &db,
            "ALTER TABLE keyset_events ALTER COLUMN label DROP NOT NULL",
        )
        .await;
        for (scope, found) in [(2, false), (1, true)] {
            execute(
                &db,
                &format!(
                    "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                     VALUES ('x{scope}', {scope}, 1, NULL, NULL)"
                ),
            )
            .await;
            for related in [false, true] {
                let order = events.order(&orders[0]);
                let traversal = events.traverse(&db, &order, 20, false, related).await;
                assert_eq!(traversal.is_none(), found, "{scope}, related {related}");
            }
        }
        pool.close().await;
        owned.finish();
    }
}

/// Six rows of scope 1 and, in a column that accepts `NULL` although the metadata
/// declares it `NOT NULL`, a `NULL` in a row of scope 2 that no read here selects.
async fn seed_drifted(db: &Database) {
    create_table(db, "NULL").await;
    execute(
        db,
        "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) VALUES \
         ('a', 1, 1, 'l', NULL), ('b', 1, 2, 'l', NULL), ('d', 1, 2, 'l', NULL), \
         ('e', 1, 4, 'l', NULL), ('f', 1, 5, 'm', 1), ('g', 1, 6, 'm', 1), \
         ('y', 2, NULL, 'l', NULL), ('z', 2, 3, 'l', NULL)",
    )
    .await;
}

/// The same drift in a row of scope 1.
const DRIFTED_ROW: &str = "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                           VALUES ('c', 1, NULL, 'l', NULL)";

/// A traversal (`None` when it did not end normally) must not end without the drifted row,
/// and must not fail because of a row it does not select.
fn assert_not_silent(traversal: Option<Vec<String>>, drifted: bool, context: &str) {
    let Some(mut seen) = traversal else {
        assert!(drifted, "a row outside the read failed it: {context}");
        return;
    };
    seen.sort();
    seen.dedup();
    let expected: &[&str] = if drifted {
        &["a", "b", "c", "d", "e", "f", "g"]
    } else {
        &["a", "b", "d", "e", "f", "g"]
    };
    assert_eq!(seen, expected, "{context}");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a disposable database container"
)]
async fn generated_traversals_never_pass_over_a_drifted_null() {
    let owned = Owned::start().await;
    let db = owned
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 2, 100));
    seed_drifted(&db).await;
    for drifted in [false, true] {
        if drifted {
            execute(&db, DRIFTED_ROW).await;
        }
        for size in [1, 2, 3] {
            for order in [
                None,
                Some(vec![asc("occurred")]),
                Some(vec![desc("occurred")]),
                Some(vec![asc("label"), asc("occurred")]),
                Some(vec![asc("label"), desc("occurred")]),
                Some(vec![asc("priority"), asc("occurred")]),
                Some(vec![asc("priority"), desc("occurred")]),
            ] {
                for backward in [false, true] {
                    let context = format!("{order:?}, size {size}, backward {backward}");
                    let traversal = traverse(size, backward, async |input| {
                        EntityQuery::<KeysetEvent>::new()
                            .filter(&event_filter())
                            .fetch_authorized_keyset_connection_with_order(
                                &db,
                                None,
                                None,
                                input,
                                order.clone(),
                            )
                            .await
                            .ok()
                    })
                    .await;
                    assert_not_silent(traversal, drifted, &context);
                }
            }
            for backward in [false, true] {
                let traversal = traverse(size, backward, async |input| {
                    db.transaction(TransactionMode::StateMachine, |tx| {
                        Box::pin(async move {
                            tx.keyset_connection_page::<KeysetEvent>(event_filter(), input)
                                .await
                        })
                    })
                    .await
                    .ok()
                })
                .await;
                assert_not_silent(
                    traversal,
                    drifted,
                    &format!("transaction, size {size}, backward {backward}"),
                );
            }
            // A scan runs forward in the configured order only.
            let traversal = scan::<KeysetEvent>(&db, size, |row| &row.id).await;
            assert_not_silent(traversal, drifted, &format!("descending scan, size {size}"));
            let traversal = scan::<KeysetAscendingEvent>(&db, size, |row| &row.id).await;
            assert_not_silent(traversal, drifted, &format!("ascending scan, size {size}"));
        }
    }

    // A drifted row that a row policy hides changes nothing: here the statement
    // carries the policy, and the caller does not filter at all.
    execute(&db, "DROP TABLE keyset_events").await;
    seed_drifted(&db).await;
    let mut restricted = db.clone();
    restricted.set_row_policy(ScopePolicy);
    for order in [vec![asc("occurred")], vec![desc("occurred")]] {
        for backward in [false, true] {
            let traversal = traverse(2, backward, async |input| {
                EntityQuery::<KeysetEvent>::new()
                    .fetch_authorized_keyset_connection_with_order(
                        &restricted,
                        None,
                        None,
                        input,
                        Some(order.clone()),
                    )
                    .await
                    .ok()
            })
            .await;
            assert_not_silent(traversal, false, &format!("policy, {order:?}, {backward}"));
        }
    }
    // A row callback judges the decoded row. Every backend now fails to decode
    // NULL in a non-Option column (#1522), so the scan fails on all three.
    execute(&db, DRIFTED_ROW).await;
    let mut restricted = db.clone();
    restricted.set_row_policy(CallbackPolicy::hiding("c"));
    let traversal = scan::<KeysetEvent>(&restricted, 2, |row| &row.id).await;
    assert_eq!(traversal, None);

    // The drifted row is all that precedes a resumed page: the probe for rows
    // before it must not report that there are none.
    for order in [vec![asc("occurred")], vec![desc("occurred")]] {
        execute(&db, "DROP TABLE keyset_events").await;
        seed_drifted(&db).await;
        let first = KeysetConnectionInput {
            first: Some(1),
            ..Default::default()
        };
        let first = page::<KeysetEvent, _>(&db, &event_filter(), Some(&order), first).await;
        let id = &first.edges[0].node.id;
        execute(&db, &format!("DELETE FROM keyset_events WHERE id = '{id}'")).await;
        execute(&db, DRIFTED_ROW).await;
        let resumed = EntityQuery::<KeysetEvent>::new()
            .filter(&event_filter())
            .fetch_authorized_keyset_connection_with_order(
                &db,
                None,
                None,
                KeysetConnectionInput {
                    first: Some(2),
                    after: first.page_info.end_cursor,
                    ..Default::default()
                },
                Some(order.clone()),
            )
            .await;
        assert!(
            resumed.is_err() || {
                let info = resumed.unwrap().page_info;
                // Or the row sorts last, and a later page reaches it.
                info.has_previous_page || info.has_next_page && !null_sorts_first(&order[0])
            },
            "{order:?}"
        );
    }
    owned.finish();
}

/// A handwritten decoder that tolerates `NULL` in a `not_null` column still
/// lets a scan judge passed-over rows with the row callback.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_scan_judges_passed_over_rows_with_the_row_callback() {
    #[derive(Clone, Debug)]
    struct LenientKeysetEvent(KeysetEvent);

    impl DatabaseEntity for LenientKeysetEvent {
        const TABLE_NAME: &'static str = KeysetEvent::TABLE_NAME;
        const PLURAL_NAME: &'static str = KeysetEvent::PLURAL_NAME;
        const PRIMARY_KEY: &'static str = KeysetEvent::PRIMARY_KEY;
        const DEFAULT_SORT: &'static str = KeysetEvent::DEFAULT_SORT;
        fn column_names() -> &'static [&'static str] {
            KeysetEvent::column_names()
        }
    }
    impl DatabaseSearchSchema for LenientKeysetEvent {}
    impl DatabaseSchema for LenientKeysetEvent {
        fn columns() -> &'static [ColumnDef] {
            KeysetEvent::columns()
        }
        fn indexes() -> &'static [IndexDef] {
            KeysetEvent::indexes()
        }
        fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
            KeysetEvent::composite_unique_indexes()
        }
    }
    impl EntityRelations for LenientKeysetEvent {
        fn relation_metadata() -> &'static [RelationMetadata] {
            KeysetEvent::relation_metadata()
        }
    }
    impl Entity for LenientKeysetEvent {
        fn entity_name() -> &'static str {
            KeysetEvent::entity_name()
        }
        fn metadata() -> &'static EntityMetadata {
            KeysetEvent::metadata()
        }
        fn repository_field_policies() -> &'static [RepositoryFieldPolicyDef] {
            KeysetEvent::repository_field_policies()
        }
    }
    impl FromSqlRow<SqliteBackend> for LenientKeysetEvent {
        fn from_row(row: &<SqliteBackend as OrmBackend>::Row) -> graphql_orm::Result<Self> {
            use graphql_orm::sqlx::Row;
            Ok(Self(KeysetEvent {
                id: row.try_get("id")?,
                scope: row.try_get("scope")?,
                occurred: row.try_get::<Option<i64>, _>("occurred_at")?.unwrap_or(0),
                label: row.try_get("label")?,
                priority: row.try_get("priority")?,
            }))
        }
    }
    impl AuthorizedKeysetEntity for LenientKeysetEvent {
        const KEYSET_ORDER: &'static [KeysetOrderColumn] = KeysetEvent::KEYSET_ORDER;
        const KEYSET_FINGERPRINT: &'static str = KeysetEvent::KEYSET_FINGERPRINT;
        const KEYSET_CURSOR_FIELDS: &'static [KeysetCursorField] =
            KeysetEvent::KEYSET_CURSOR_FIELDS;
        fn keyset_values(&self) -> Vec<KeysetValue> {
            self.0.keyset_values()
        }
    }
    struct LenientCallbackPolicy(&'static str);
    impl RowPolicy for LenientCallbackPolicy {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>>
        {
            Box::pin(async { Ok(ReadVisibility::CallbackOnly) })
        }
        fn can_read_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            row: &'a (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let prefix = self.0;
            let visible = row
                .downcast_ref::<LenientKeysetEvent>()
                .is_some_and(|event| !event.0.id.starts_with(prefix));
            Box::pin(async move { Ok(visible) })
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
            Box::pin(async { Ok(true) })
        }
    }

    let owned = Owned::start().await;
    let db = owned
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 2, 200));
    let hidden = |count: i64| {
        format!(
            "WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < {count}) \
             INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
             SELECT 'c' || n, 1, NULL, 'l', NULL FROM numbers"
        )
    };
    let visible = "INSERT INTO keyset_events (id, scope, occurred_at, label, priority) \
                   VALUES ('h', 1, NULL, 'l', NULL)";
    for (rows, ends) in [
        (vec![], true),
        // All hidden, up to as many as the scan judges.
        (vec![hidden(1)], true),
        (vec![hidden(99)], true),
        (vec![hidden(100)], false),
        // One that the callback shows, alone and after hidden ones.
        (vec![visible.to_string()], false),
        (vec![hidden(98), visible.to_string()], false),
    ] {
        seed_drifted(&db).await;
        for sql in &rows {
            execute(&db, sql).await;
        }
        let mut restricted = db.clone();
        restricted.set_row_policy(LenientCallbackPolicy("c"));
        let seen = scan::<LenientKeysetEvent>(&restricted, 2, |row| &row.0.id).await;
        let expected = ["g", "f", "e", "d", "b", "a"].map(str::to_string).to_vec();
        assert_eq!(seen, ends.then_some(expected), "{rows:?}");
        execute(&db, "DROP TABLE keyset_events").await;
    }
    owned.finish();
}

/// Every id of a scan, or `None` when one of its pages failed.
async fn scan<T>(db: &Database, size: i64, id: impl Fn(&T) -> &str) -> Option<Vec<String>>
where
    T: AuthorizedKeysetEntity + FromSqlRow<DefaultBackend> + Clone + Send + Sync + 'static,
{
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = EntityQuery::<T>::new()
            .filter(&event_filter())
            .fetch_authorized_scan(
                db,
                None,
                None,
                AuthorizedScanInput {
                    limit: Some(size),
                    after,
                    ..Default::default()
                },
            )
            .await
            .ok()?;
        seen.extend(page.nodes.iter().map(|row| id(row).to_string()));
        assert!(seen.len() < 50, "the scan does not end: {seen:?}");
        after = page.page_info.continuation;
        if after.is_none() {
            return Some(seen);
        }
    }
}

/// Where the backend itself places `NULL` in this order.
fn null_sorts_first(part: &KeysetOrderColumn) -> bool {
    (part.direction == KeysetDirection::Desc) == cfg!(feature = "postgres")
}

/// Every id of a traversal, or `None` when it reported the drift instead of ending.
async fn traverse(
    size: i64,
    backward: bool,
    mut page: impl AsyncFnMut(KeysetConnectionInput) -> Option<Connection<KeysetEvent>>,
) -> Option<Vec<String>> {
    let mut seen = Vec::new();
    let mut position = None;
    for _ in 0..50 {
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
        let page = page(input).await?;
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
            return Some(seen);
        }
    }
    panic!("the traversal does not end: {seen:?}");
}

/// `NOT NULL` metadata over a column that accepts `NULL` is a schema mismatch
/// that validation reports.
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
    // A page that reaches the row fails with a decode error on every backend (#1522).
    KeysetEvent::keyset_page(db, event_filter(), Default::default())
        .await
        .unwrap_err();
    owned.finish();
}
