//! Server-derived scalar filtering, ordering, keyset cursor clock pinning,
//! authorized-page pinned clocks, and policy composition (#1026).

// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "mssql"),
    all(feature = "postgres", feature = "mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "mssql"))]

#[cfg(feature = "mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::async_graphql::{Context, Request};
use graphql_orm::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

mod fixture_schema {
    use graphql_orm::prelude::*;

    #[derive(
        graphql_orm::async_graphql::Enum,
        Copy,
        Clone,
        Debug,
        Eq,
        PartialEq,
        serde::Serialize,
        serde::Deserialize,
    )]
    pub enum DeliveryWindowState {
        Cancelled,
        Expired,
        Open,
    }

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        Clone,
        Debug,
        PartialEq,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "delivery_windows",
            plural = "DeliveryWindows",
            auth = "none",
            keyset = "state asc, id asc"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "delivery_windows",
            plural = "DeliveryWindows",
            auth = "none",
            keyset = "state asc, id asc"
        )
    )]
    #[cfg_attr(
        feature = "mssql",
        graphql_entity(
            backend = "mssql",
            schema_policy = "external_writable",
            table = "delivery_windows",
            plural = "DeliveryWindows",
            auth = "none",
            keyset = "state asc, id asc"
        )
    )]
    #[graphql_orm(derived_scalar(
        name = "state",
        enum_type = "DeliveryWindowState",
        variants = [Cancelled, Expired, Open],
        expression = "CASE WHEN cancelled_at IS NOT NULL THEN Cancelled WHEN expires_at <= :now THEN Expired ELSE Open END",
        description = "Current server-derived delivery window state",
    ))]
    pub struct DeliveryWindow {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub tenant_id: String,
        #[filterable(type = "int64")]
        #[sortable]
        pub expires_at: i64,
        #[filterable(type = "int64")]
        #[graphql_orm(read_policy = "window.cancelled_at")]
        pub cancelled_at: Option<i64>,
    }

    #[cfg(feature = "sqlite")]
    schema_roots! { backend: "sqlite", auth: "none", entities: [DeliveryWindow], }
    #[cfg(feature = "postgres")]
    schema_roots! { backend: "postgres", auth: "none", entities: [DeliveryWindow], }
    #[cfg(feature = "mssql")]
    schema_roots! { backend: "mssql", schema_policy: "external_writable", auth: "none", entities: [DeliveryWindow], }
}

use fixture_schema::*;

#[derive(Clone)]
struct Tenant(String);

#[derive(Clone, Default)]
struct WindowAuthority {
    deny_cancelled_at: Arc<AtomicBool>,
}

impl EntityPolicy for WindowAuthority {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

impl RowPolicy for WindowAuthority {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        let tenant = ctx
            .and_then(|c| c.data_opt::<Tenant>())
            .map(|t| t.0.clone())
            .unwrap_or_else(|| "tenant-a".to_owned());
        Box::pin(async move {
            let filter = DeliveryWindowWhereInput {
                tenant_id: Some(StringFilter {
                    eq: Some(tenant),
                    ..Default::default()
                }),
                ..Default::default()
            };
            Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                DefaultBackend,
                _,
            >(&filter)?))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let tenant = ctx
            .and_then(|c| c.data_opt::<Tenant>())
            .map(|t| t.0.clone())
            .unwrap_or_else(|| "tenant-a".to_owned());
        Box::pin(async move {
            let row = row.downcast_ref::<DeliveryWindow>().unwrap();
            Ok(row.tenant_id == tenant)
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

impl FieldPolicy for WindowAuthority {
    fn can_read_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        key: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(
                key != Some("window.cancelled_at")
                    || !self.deny_cancelled_at.load(Ordering::SeqCst),
            )
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        key: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(
                key != Some("window.cancelled_at")
                    || !self.deny_cancelled_at.load(Ordering::SeqCst),
            )
        })
    }
}

#[cfg(feature = "sqlite")]
struct FixtureOwner;
#[cfg(feature = "sqlite")]
impl FixtureOwner {
    fn cleanup(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }
}
#[cfg(feature = "postgres")]
type FixtureOwner = owned_postgres::OwnedPostgres;
#[cfg(feature = "mssql")]
type FixtureOwner = owned_mssql::OwnedSqlServer;

const PAGE_KEY: [u8; 32] = [0x42; 32];

struct Fixture {
    db: Database,
    authority: WindowAuthority,
    owner: FixtureOwner,
}

async fn setup_fixture(label: &str) -> Result<Fixture, Box<dyn std::error::Error>> {
    let _ = label;
    #[cfg(feature = "sqlite")]
    let (mut db, owner) = (
        Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?,
        FixtureOwner,
    );
    #[cfg(feature = "postgres")]
    let (mut db, owner) = {
        let owner = FixtureOwner::start(label)?;
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&owner.url)
            .await?;
        (Database::new(pool), owner)
    };
    #[cfg(feature = "mssql")]
    let (mut db, owner) = {
        let owner = FixtureOwner::start().await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        (
            Database::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build(),
            owner,
        )
    };

    <DefaultBackend as WriteBackend>::execute_with_binds(
        db.pool(),
        "CREATE TABLE delivery_windows (\
            id VARCHAR(64) PRIMARY KEY, \
            tenant_id VARCHAR(64) NOT NULL, \
            expires_at BIGINT NOT NULL, \
            cancelled_at BIGINT NULL\
        )",
        &[],
    )
    .await?;

    // Clock T1 = 1_700_000_100:
    //   w-open      (tenant-a): expires_at = T1 + 100 (Open at T1; Expired at T2 = T1 + 150)
    //   w-expired   (tenant-a): expires_at = T1 - 10  (Expired at T1)
    //   w-cancelled (tenant-a): expires_at = T1 + 500, cancelled_at = T1 - 5 (Cancelled at T1)
    //   w-other     (tenant-b): expires_at = T1 + 200 (Open, hidden by row policy for tenant-a)
    let rows = [
        ("w-open", "tenant-a", 1_700_000_200_i64, None),
        ("w-expired", "tenant-a", 1_700_000_090_i64, None),
        (
            "w-cancelled",
            "tenant-a",
            1_700_000_600_i64,
            Some(1_700_000_095_i64),
        ),
        ("w-other", "tenant-b", 1_700_000_300_i64, None),
    ];
    for (id, tenant_id, expires_at, cancelled_at) in rows {
        let sql = match DefaultBackend::DIALECT {
            DatabaseBackend::Postgres => {
                "INSERT INTO delivery_windows (id, tenant_id, expires_at, cancelled_at) VALUES ($1, $2, $3, $4)"
            }
            DatabaseBackend::Mssql => {
                "INSERT INTO delivery_windows (id, tenant_id, expires_at, cancelled_at) VALUES (@P1, @P2, @P3, @P4)"
            }
            _ => {
                "INSERT INTO delivery_windows (id, tenant_id, expires_at, cancelled_at) VALUES (?, ?, ?, ?)"
            }
        };
        let cancelled = match cancelled_at {
            Some(ts) => SqlValue::Int(ts),
            None => SqlValue::IntNull,
        };
        <DefaultBackend as WriteBackend>::execute_with_binds(
            db.pool(),
            sql,
            &[
                SqlValue::String(id.to_owned()),
                SqlValue::String(tenant_id.to_owned()),
                SqlValue::Int(expires_at),
                cancelled,
            ],
        )
        .await?;
    }

    let authority = WindowAuthority::default();
    db.set_entity_policy(authority.clone());
    db.set_row_policy(authority.clone());
    db.set_field_policy(authority.clone());
    let keys = AuthorizedPageKeys::new("k1", PAGE_KEY)?;
    let page_cfg = AuthorizedPageConfig::new(keys, 2, 16)?
        .with_max_page_size(10)?
        .with_cursor_ttl(Duration::from_secs(60))?;
    let db = db.with_authorized_page_config(page_cfg);
    Ok(Fixture {
        db,
        authority,
        owner,
    })
}

fn error_code(response: &graphql_orm::async_graphql::Response) -> Option<String> {
    let err = response.errors.first()?;
    match err.extensions.as_ref()?.get("code")? {
        graphql_orm::async_graphql::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn error_reason(response: &graphql_orm::async_graphql::Response) -> Option<String> {
    let err = response.errors.first()?;
    match err.extensions.as_ref()?.get("reason")? {
        graphql_orm::async_graphql::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "starts disposable PostgreSQL")]
#[cfg_attr(feature = "mssql", ignore = "starts disposable SQL Server")]
async fn derived_scalar_filter_order_keyset_clock_and_policy_contract()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture("derived-scalar-filters").await?;
    let schema = schema_builder(fixture.db.clone()).finish();
    let t1 = PolicyClock::from_unix_seconds(1_700_000_100)?;
    let t2 = PolicyClock::from_unix_seconds(1_700_000_250)?;

    // 1. Metadata & SDL checks: derived field is excluded from columns, inputs, and Changed subscriptions.
    assert!(
        !DeliveryWindow::column_names().contains(&"state"),
        "derived scalar must not be a persisted DB column"
    );
    assert!(
        DeliveryWindow::columns().iter().all(|c| c.name != "state"),
        "derived scalar must not appear in migration/backup columns"
    );
    assert_eq!(
        DeliveryWindow::subscription_field_policy("state"),
        Some(("state", false, None)),
        "derived scalar must not be subscribable as a persisted scalar"
    );
    let sdl = schema.sdl();
    assert!(sdl.contains("enum DeliveryWindowState"));
    assert!(sdl.contains("input DeliveryWindowStateFilter"));
    let create_input_block = sdl
        .split("input CreateDeliveryWindowInput")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap_or("");
    assert!(
        !create_input_block.contains("state"),
        "derived scalar must not appear in CreateInput: {create_input_block}"
    );
    let update_input_block = sdl
        .split("input UpdateDeliveryWindowInput")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap_or("");
    assert!(
        !update_input_block.contains("state"),
        "derived scalar must not appear in UpdateInput: {update_input_block}"
    );

    // 2. Generated `where` (`eq`, `inList`, `ne`) + `orderBy` + `totalCount` + row policy composition.
    let list_all = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindows(orderBy: [{ state: ASC }]) {
                        edges { node { id state } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(list_all.errors.is_empty(), "{:?}", list_all.errors);
    let data = list_all.data.into_json()?;
    let ids: Vec<(&str, &str)> = data["deliveryWindows"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["node"]["id"].as_str().unwrap(),
                e["node"]["state"].as_str().unwrap(),
            )
        })
        .collect();
    // Row policy excludes w-other (tenant-b); order is Cancelled < Expired < Open.
    assert_eq!(
        ids,
        vec![
            ("w-cancelled", "CANCELLED"),
            ("w-expired", "EXPIRED"),
            ("w-open", "OPEN"),
        ]
    );
    assert_eq!(data["deliveryWindows"]["pageInfo"]["totalCount"], 3);

    // Filter `eq: EXPIRED` at T1 -> only w-expired.
    let eq_expired = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindows(where: { state: { eq: EXPIRED } }) {
                        edges { node { id state } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(eq_expired.errors.is_empty(), "{:?}", eq_expired.errors);
    let eq_json = eq_expired.data.into_json()?;
    assert_eq!(eq_json["deliveryWindows"]["pageInfo"]["totalCount"], 1);
    assert_eq!(
        eq_json["deliveryWindows"]["edges"][0]["node"]["id"],
        "w-expired"
    );

    // Advancing clock to T2 without writing any row makes w-open flip to EXPIRED.
    let eq_expired_t2 = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindows(
                        where: { state: { eq: EXPIRED } }
                        orderBy: [{ id: ASC }]
                    ) {
                        edges { node { id state } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .data(t2)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(
        eq_expired_t2.errors.is_empty(),
        "{:?}",
        eq_expired_t2.errors
    );
    let eq_t2_json = eq_expired_t2.data.into_json()?;
    assert_eq!(eq_t2_json["deliveryWindows"]["pageInfo"]["totalCount"], 2);
    let expired_ids: Vec<&str> = eq_t2_json["deliveryWindows"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["node"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(expired_ids, vec!["w-expired", "w-open"]);

    // Filter `inList: [OPEN, EXPIRED]` and `ne: CANCELLED` at T1 + DESC ordering.
    let in_and_ne = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindows(
                        where: { state: { inList: [OPEN, EXPIRED], ne: CANCELLED } }
                        orderBy: [{ state: DESC }]
                    ) {
                        edges { node { id state } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(in_and_ne.errors.is_empty(), "{:?}", in_and_ne.errors);
    let in_json = in_and_ne.data.into_json()?;
    assert_eq!(in_json["deliveryWindows"]["pageInfo"]["totalCount"], 2);
    let in_ids: Vec<&str> = in_json["deliveryWindows"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["node"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(in_ids, vec!["w-open", "w-expired"]);

    // Filter `notIn: [CANCELLED]` combined with `not: { state: { eq: EXPIRED } }` -> only w-open.
    let not_in_and_not = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindows(
                        where: {
                            state: { notIn: [CANCELLED] }
                            not: { state: { eq: EXPIRED } }
                        }
                    ) {
                        edges { node { id state } }
                        pageInfo { totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(
        not_in_and_not.errors.is_empty(),
        "{:?}",
        not_in_and_not.errors
    );
    let not_json = not_in_and_not.data.into_json()?;
    assert_eq!(not_json["deliveryWindows"]["pageInfo"]["totalCount"], 1);
    assert_eq!(
        not_json["deliveryWindows"]["edges"][0]["node"]["id"],
        "w-open"
    );

    // Missing PolicyClock fails closed with AUTHORIZATION_MISCONFIGURED.
    let no_clock = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindows(where: { state: { eq: OPEN } }) {
                        edges { node { id state } }
                    }
                }"#,
            )
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert_eq!(
        error_code(&no_clock).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );

    // 3. Keyset pagination across pages + counts + refusal on incompatible clock.
    let page1 = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindowsKeyset(
                        orderBy: [{ state: ASC }]
                        page: { limit: 2, includeTotalCount: true }
                    ) {
                        edges { cursor node { id state } }
                        pageInfo { hasNextPage endCursor totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(page1.errors.is_empty(), "{:?}", page1.errors);
    let p1 = page1.data.into_json()?;
    assert_eq!(p1["deliveryWindowsKeyset"]["pageInfo"]["totalCount"], 3);
    assert_eq!(p1["deliveryWindowsKeyset"]["pageInfo"]["hasNextPage"], true);
    let p1_ids: Vec<&str> = p1["deliveryWindowsKeyset"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["node"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(p1_ids, vec!["w-cancelled", "w-expired"]);
    let cursor = p1["deliveryWindowsKeyset"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_owned();

    // Continuation at the SAME server clock T1 succeeds and yields w-open.
    let page2 = schema
        .execute(
            Request::new(format!(
                r#"query {{
                    deliveryWindowsKeyset(
                        orderBy: [{{ state: ASC }}]
                        page: {{ after: "{cursor}", limit: 2, includeTotalCount: true }}
                    ) {{
                        edges {{ node {{ id state }} }}
                        pageInfo {{ hasNextPage hasPreviousPage totalCount }}
                    }}
                }}"#
            ))
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(page2.errors.is_empty(), "{:?}", page2.errors);
    let p2 = page2.data.into_json()?;
    assert_eq!(p2["deliveryWindowsKeyset"]["pageInfo"]["totalCount"], 3);
    assert_eq!(
        p2["deliveryWindowsKeyset"]["pageInfo"]["hasNextPage"],
        false
    );
    assert_eq!(
        p2["deliveryWindowsKeyset"]["pageInfo"]["hasPreviousPage"],
        true
    );
    assert_eq!(
        p2["deliveryWindowsKeyset"]["edges"][0]["node"]["id"],
        "w-open"
    );
    assert_eq!(
        p2["deliveryWindowsKeyset"]["edges"][0]["node"]["state"],
        "OPEN"
    );

    // Continuation at an INCOMPATIBLE server clock T2 is refused with CURSOR_INVALID.
    let incompatible = schema
        .execute(
            Request::new(format!(
                r#"query {{
                    deliveryWindowsKeyset(
                        orderBy: [{{ state: ASC }}]
                        page: {{ after: "{cursor}", limit: 2 }}
                    ) {{
                        edges {{ node {{ id state }} }}
                    }}
                }}"#
            ))
            .data(t2)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert_eq!(error_code(&incompatible).as_deref(), Some("CURSOR_INVALID"));

    // Default configured keyset ("state asc, id asc") + backward continuation (`before` / `last`).
    let default_p1 = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindowsKeyset(page: { limit: 2, includeTotalCount: true }) {
                        edges { cursor node { id state } }
                        pageInfo { hasNextPage endCursor totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(default_p1.errors.is_empty(), "{:?}", default_p1.errors);
    let dp1 = default_p1.data.into_json()?;
    assert_eq!(dp1["deliveryWindowsKeyset"]["pageInfo"]["totalCount"], 3);
    let dp1_end = dp1["deliveryWindowsKeyset"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let default_p2 = schema
        .execute(
            Request::new(format!(
                r#"query {{
                    deliveryWindowsKeyset(page: {{ after: "{dp1_end}", limit: 2 }}) {{
                        edges {{ cursor node {{ id state }} }}
                        pageInfo {{ startCursor hasPreviousPage hasNextPage }}
                    }}
                }}"#
            ))
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(default_p2.errors.is_empty(), "{:?}", default_p2.errors);
    let dp2 = default_p2.data.into_json()?;
    assert_eq!(
        dp2["deliveryWindowsKeyset"]["edges"][0]["node"]["id"],
        "w-open"
    );
    let dp2_start = dp2["deliveryWindowsKeyset"]["pageInfo"]["startCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let back_page = EntityQuery::<DeliveryWindow, DefaultBackend>::new()
        .with_policy_clock(t1)
        .fetch_authorized_keyset_connection(
            &fixture.db,
            None,
            None,
            KeysetConnectionInput {
                before: Some(dp2_start),
                last: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let bp_ids: Vec<&str> = back_page
        .edges
        .iter()
        .map(|edge| edge.node.id.as_str())
        .collect();
    assert_eq!(bp_ids, vec!["w-cancelled", "w-expired"]);

    // Filter-only clock dependency (orderBy is physical `id`, derived scalar only in `where`)
    // still binds the clock into the keyset cursor and refuses continuation at T2.
    let filter_only_p1 = schema
        .execute(
            Request::new(
                r#"query {
                    deliveryWindowsKeyset(
                        where: { state: { inList: [EXPIRED, OPEN] } }
                        orderBy: [{ id: ASC }]
                        page: { limit: 1, includeTotalCount: true }
                    ) {
                        edges { node { id state } }
                        pageInfo { endCursor totalCount }
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(
        filter_only_p1.errors.is_empty(),
        "{:?}",
        filter_only_p1.errors
    );
    let fp1 = filter_only_p1.data.into_json()?;
    assert_eq!(fp1["deliveryWindowsKeyset"]["pageInfo"]["totalCount"], 2);
    let fp1_cursor = fp1["deliveryWindowsKeyset"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let filter_only_bad_clock = schema
        .execute(
            Request::new(format!(
                r#"query {{
                    deliveryWindowsKeyset(
                        where: {{ state: {{ inList: [EXPIRED, OPEN] }} }}
                        orderBy: [{{ id: ASC }}]
                        page: {{ after: "{fp1_cursor}", limit: 1 }}
                    ) {{
                        edges {{ node {{ id }} }}
                    }}
                }}"#
            ))
            .data(t2)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert_eq!(
        error_code(&filter_only_bad_clock).as_deref(),
        Some("CURSOR_INVALID")
    );

    // 4. Signed cursor-pinned `AuthorizedPageBinding` + `fetch_authorized_page_with_clock`.
    // Page 1 at T_pin = 1_700_000_195 (w-open expires at +5s, still Open).
    // Page 2 arrives at T_pin + 10s (within 60s TTL, past w-open's expires_at!).
    // Pinned clock retains T_pin so w-open stays Open and page boundary never shifts!
    let t_pin = PolicyClock::from_unix_seconds(1_700_000_195)?;
    let t_pin_later = PolicyClock::from_unix_seconds(1_700_000_205)?;
    let t_pin_expired = PolicyClock::from_unix_seconds(1_700_000_260)?;
    let binding = AuthorizedPageBinding::builder()
        .component("tenant", "tenant-a")
        .component("endpoint", "delivery_windows")
        .build()?;
    let open_or_expired = DeliveryWindowWhereInput {
        state: Some(DeliveryWindowStateFilter {
            in_list: Some(vec![
                DeliveryWindowState::Expired,
                DeliveryWindowState::Open,
            ]),
            ..Default::default()
        }),
        ..Default::default()
    };

    let auth_p1 = EntityQuery::<DeliveryWindow, DefaultBackend>::new()
        .filter_with_entity_matching(&open_or_expired)
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(binding.clone())
                .limit(Some(1))
                .with_pinned_clock(t_pin),
        )
        .await
        .unwrap();
    assert_eq!(auth_p1.policy_clock, t_pin);
    assert_eq!(auth_p1.nodes.len(), 1);
    assert_eq!(auth_p1.nodes[0].id, "w-expired");
    assert_eq!(
        auth_p1.nodes[0].eval_state(auth_p1.policy_clock),
        DeliveryWindowState::Expired
    );
    let sealed_cursor = auth_p1
        .page_info
        .continuation
        .clone()
        .expect("page 1 has continuation");

    // Continuation at T_pin + 10s (past w-open's expires_at, within 60s TTL) keeps pinned T_pin!
    let auth_p2 = EntityQuery::<DeliveryWindow, DefaultBackend>::new()
        .filter_with_entity_matching(&open_or_expired)
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(binding.clone())
                .after(Some(sealed_cursor.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_pin_later),
        )
        .await
        .unwrap();
    assert_eq!(auth_p2.policy_clock, t_pin);
    assert_eq!(auth_p2.nodes.len(), 1);
    assert_eq!(auth_p2.nodes[0].id, "w-open");
    assert_eq!(
        auth_p2.nodes[0].eval_state(auth_p2.policy_clock),
        DeliveryWindowState::Open
    );

    // Exact clock mode refuses shifted T_pin + 10s with AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE.
    let exact_err = EntityQuery::<DeliveryWindow, DefaultBackend>::new()
        .filter_with_entity_matching(&open_or_expired)
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(binding.clone())
                .after(Some(sealed_cursor.clone()))
                .limit(Some(2))
                .with_exact_clock(t_pin_later),
        )
        .await
        .unwrap_err();
    let exact_resp = graphql_orm::async_graphql::Response::from_errors(vec![
        exact_err.into_server_error(graphql_orm::async_graphql::Pos::default()),
    ]);
    assert_eq!(error_code(&exact_resp).as_deref(), Some("CURSOR_INVALID"));
    assert_eq!(
        error_reason(&exact_resp).as_deref(),
        Some(AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON)
    );

    // Eagerly binding a different clock via `.filter(&...)` before a pinned-clock continuation
    // must fail closed rather than mixing clocks between WHERE and ORDER BY.
    let eager_conflict = EntityQuery::<DeliveryWindow, DefaultBackend>::new()
        .with_policy_clock(t_pin_later)
        .filter(&open_or_expired)
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(binding.clone())
                .after(Some(sealed_cursor.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_pin_later),
        )
        .await
        .unwrap_err();
    let eager_resp = graphql_orm::async_graphql::Response::from_errors(vec![
        eager_conflict.into_server_error(graphql_orm::async_graphql::Pos::default()),
    ]);
    assert_eq!(
        error_code(&eager_resp).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );

    // Past cursor TTL (T_pin + 65s) is refused with AUTHORIZED_PAGE_CURSOR_EXPIRED.
    let ttl_err = EntityQuery::<DeliveryWindow, DefaultBackend>::new()
        .filter_with_entity_matching(&open_or_expired)
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(binding)
                .after(Some(sealed_cursor))
                .limit(Some(2))
                .with_pinned_clock(t_pin_expired),
        )
        .await
        .unwrap_err();
    let ttl_resp = graphql_orm::async_graphql::Response::from_errors(vec![
        ttl_err.into_server_error(graphql_orm::async_graphql::Pos::default()),
    ]);
    assert_eq!(error_code(&ttl_resp).as_deref(), Some("CURSOR_INVALID"));
    assert_eq!(
        error_reason(&ttl_resp).as_deref(),
        Some(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON)
    );

    // 5. Field policy oracle guard: denying `window.cancelled_at` refuses filtering,
    //    ordering, keyset ordering, and reading `state` with FORBIDDEN.
    fixture
        .authority
        .deny_cancelled_at
        .store(true, Ordering::SeqCst);
    for query in [
        r#"query { deliveryWindows(where: { state: { eq: CANCELLED } }) { edges { node { id } } } }"#,
        r#"query { deliveryWindows(orderBy: [{ state: ASC }]) { edges { node { id } } } }"#,
        r#"query { deliveryWindowsKeyset(orderBy: [{ state: ASC }], page: { limit: 2 }) { edges { node { id } } } }"#,
        r#"query { deliveryWindows { edges { node { id state } } } }"#,
    ] {
        let denied = schema
            .execute(Request::new(query).data(t1).data(Tenant("tenant-a".into())))
            .await;
        assert_eq!(
            error_code(&denied).as_deref(),
            Some("FORBIDDEN"),
            "expected FORBIDDEN for query: {query}, got: {:?}",
            denied.errors
        );
    }
    fixture
        .authority
        .deny_cancelled_at
        .store(false, Ordering::SeqCst);

    // 6. Bulk write filter refuses derived scalar predicates.
    let bulk_delete = schema
        .execute(
            Request::new(
                r#"mutation {
                    deleteDeliveryWindows(where: { state: { eq: EXPIRED } }) {
                        success
                        error
                    }
                }"#,
            )
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(bulk_delete.errors.is_empty(), "{:?}", bulk_delete.errors);
    let bulk_json = bulk_delete.data.into_json()?;
    assert_eq!(bulk_json["deleteDeliveryWindows"]["success"], false);
    assert!(
        bulk_json["deleteDeliveryWindows"]["error"]
            .as_str()
            .is_some_and(|msg| !msg.is_empty()),
        "expected bulk write refusal error message: {bulk_json}"
    );

    fixture.owner.cleanup()?;
    Ok(())
}

// ============================================================================
// Round-2 Review Regressions & Cross-Backend Parity Tests
// ============================================================================

mod round2_schema {
    use graphql_orm::async_graphql::{Context, Object, SimpleObject};
    use graphql_orm::prelude::*;

    #[derive(
        graphql_orm::async_graphql::Enum,
        Copy,
        Clone,
        Debug,
        Eq,
        PartialEq,
        serde::Serialize,
        serde::Deserialize,
    )]
    pub enum WindowStatus {
        Cancelled,
        Expired,
        Open,
    }

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "r2_projects",
            plural = "R2Projects",
            auth = "none",
            default_sort = "id ASC",
            keyset = "id asc",
            aggregate = true
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "r2_projects",
            plural = "R2Projects",
            auth = "none",
            default_sort = "id ASC",
            keyset = "id asc",
            aggregate = true
        )
    )]
    #[cfg_attr(
        feature = "mssql",
        graphql_entity(
            backend = "mssql",
            schema_policy = "external_writable",
            table = "r2_projects",
            plural = "R2Projects",
            auth = "none",
            default_sort = "id ASC",
            keyset = "id asc",
            aggregate = true
        )
    )]
    pub struct R2Project {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[graphql(skip)]
        #[relation(
            target = "R2Window",
            from = "id",
            to = "project_id",
            multiple,
            filter,
            emit_fk = false
        )]
        pub windows: Vec<R2Window>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "r2_windows",
            plural = "R2Windows",
            auth = "none",
            default_sort = "id ASC",
            keyset = "state asc, id asc",
            aggregate = true
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "r2_windows",
            plural = "R2Windows",
            auth = "none",
            default_sort = "id ASC",
            keyset = "state asc, id asc",
            aggregate = true
        )
    )]
    #[cfg_attr(
        feature = "mssql",
        graphql_entity(
            backend = "mssql",
            schema_policy = "external_writable",
            table = "r2_windows",
            plural = "R2Windows",
            auth = "none",
            default_sort = "id ASC",
            keyset = "state asc, id asc",
            aggregate = true
        )
    )]
    #[graphql_orm(derived_scalar(
        name = "state",
        enum_type = "WindowStatus",
        variants = [Cancelled, Expired, Open],
        expression = "CASE WHEN cancelled_at IS NOT NULL THEN Cancelled WHEN expires_at <= :now THEN Expired ELSE Open END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "liveness",
        expression = "CASE WHEN cancelled_at IS NULL THEN 'live' ELSE 'dead' END",
    ))]
    pub struct R2Window {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub project_id: String,
        #[filterable(type = "int64")]
        #[sortable]
        pub expires_at: i64,
        #[filterable(type = "int64")]
        #[graphql_orm(read_policy = "r2.cancelled_at")]
        pub cancelled_at: Option<i64>,
        #[graphql(skip)]
        #[relation(
            target = "R2WindowNote",
            from = "id",
            to = "window_id",
            multiple,
            filter,
            emit_fk = false
        )]
        pub notes: Vec<R2WindowNote>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "r2_window_notes",
            plural = "R2WindowNotes",
            auth = "none",
            default_sort = "id ASC"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "r2_window_notes",
            plural = "R2WindowNotes",
            auth = "none",
            default_sort = "id ASC"
        )
    )]
    #[cfg_attr(
        feature = "mssql",
        graphql_entity(
            backend = "mssql",
            schema_policy = "external_writable",
            table = "r2_window_notes",
            plural = "R2WindowNotes",
            auth = "none",
            default_sort = "id ASC"
        )
    )]
    pub struct R2WindowNote {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub window_id: String,
    }

    impl BatchLoadEntity for R2Window {
        fn batch_column() -> &'static str {
            "project_id"
        }

        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "project_id")
        }
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "r2_secrets",
            plural = "R2Secrets",
            auth = "none",
            default_sort = "id ASC"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "r2_secrets",
            plural = "R2Secrets",
            auth = "none",
            default_sort = "id ASC"
        )
    )]
    #[cfg_attr(
        feature = "mssql",
        graphql_entity(
            backend = "mssql",
            schema_policy = "external_writable",
            table = "r2_secrets",
            plural = "R2Secrets",
            auth = "none",
            default_sort = "id ASC"
        )
    )]
    #[graphql_orm(derived_scalar(
        name = "has_token",
        expression = "CASE WHEN token IS NULL THEN 'no' WHEN token = 'admin' THEN 'admin' ELSE 'yes' END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "tier_summary",
        expression = "CASE WHEN tier = 'gold' AND region = 'eu' THEN 'eu_gold' ELSE 'other' END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "code_present",
        expression = "CASE WHEN internal_code IS NULL THEN 'absent' ELSE 'present' END",
    ))]
    pub struct R2Secret {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[graphql_orm(sensitive)]
        pub token: Option<String>,
        #[graphql_orm(classification = "restricted")]
        pub tier: String,
        #[graphql_orm(classification = "confidential")]
        pub region: String,
        #[graphql_orm(non_exportable)]
        pub internal_code: Option<String>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "r2_parity_items",
            plural = "R2ParityItems",
            auth = "none",
            default_sort = "id ASC",
            keyset = "code_bucket asc, id asc"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "r2_parity_items",
            plural = "R2ParityItems",
            auth = "none",
            default_sort = "id ASC",
            keyset = "code_bucket asc, id asc"
        )
    )]
    #[cfg_attr(
        feature = "mssql",
        graphql_entity(
            backend = "mssql",
            schema_policy = "external_writable",
            table = "r2_parity_items",
            plural = "R2ParityItems",
            auth = "none",
            default_sort = "id ASC",
            keyset = "code_bucket asc, id asc"
        )
    )]
    #[graphql_orm(derived_scalar(
        name = "code_bucket",
        expression = "CASE WHEN code IS NULL THEN 'null' WHEN code = 'Closed' THEN 'exact_closed' WHEN code IN ('a', 'b') THEN 'exact_ab' WHEN code < 'a ' THEN 'lt_a_space' ELSE 'other' END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "space_order",
        expression = "CASE WHEN code IS NULL THEN 'z_null' WHEN code < 'a ' THEN 'before_a_space' WHEN code = 'a ' THEN 'eq_a_space' ELSE 'after_a_space' END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "deadline_state",
        expression = "CASE WHEN deadline_text <= :now THEN 'due' ELSE 'future' END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "deadline_range_state",
        expression = "CASE WHEN deadline_text <= :now THEN 'due' WHEN deadline_text > :now THEN 'future' ELSE 'unknown' END",
    ))]
    #[graphql_orm(derived_scalar(
        name = "deadline_literal_state",
        expression = "CASE WHEN deadline_text <= '2023-11-14' THEN 'on_or_before' ELSE 'after' END",
    ))]
    #[cfg_attr(
        any(feature = "postgres", feature = "mssql"),
        graphql_orm(derived_scalar(
            name = "chrono_state",
            expression = "CASE WHEN expires_utc <= :now THEN 'due' ELSE 'future' END",
        ))
    )]
    #[cfg_attr(
        feature = "time",
        graphql_orm(derived_scalar(
            name = "offset_state",
            expression = "CASE WHEN expires_offset <= :now THEN 'due' ELSE 'future' END",
        ))
    )]
    pub struct R2ParityItem {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        #[sortable]
        pub code: Option<String>,
        #[filterable(type = "date")]
        pub deadline_text: String,
        #[cfg(any(feature = "postgres", feature = "mssql"))]
        #[filterable(type = "date")]
        pub expires_utc: graphql_orm::chrono::DateTime<graphql_orm::chrono::Utc>,
        #[cfg(feature = "time")]
        #[graphql_orm(time_offset_datetime)]
        #[filterable(type = "date")]
        pub expires_offset: time::OffsetDateTime,
    }

    #[derive(SimpleObject)]
    pub struct PinnedWindowPageOutput {
        pub nodes: Vec<PinnedClockNode<R2Window>>,
        pub continuation: Option<String>,
    }

    #[derive(SimpleObject)]
    pub struct PinnedProjectPageOutput {
        pub nodes: Vec<PinnedClockNode<R2Project>>,
        pub continuation: Option<String>,
    }

    #[derive(Default)]
    pub struct PinnedClockCustomOpsCustomOperations;

    #[graphql_orm_root_fields]
    #[Object]
    impl PinnedClockCustomOpsCustomOperations {
        async fn pinned_windows_page(
            &self,
            ctx: &Context<'_>,
            after: Option<String>,
            limit: Option<i64>,
        ) -> graphql_orm::async_graphql::Result<PinnedWindowPageOutput> {
            let db = graphql_orm::db::request_database::<DefaultBackend>(ctx)?;
            let now = require_policy_clock(ctx)?;
            let binding = AuthorizedPageBinding::builder()
                .component("endpoint", "pinned_windows")
                .build()
                .map_err(|e| e.into_graphql_error())?;
            let filter = R2WindowWhereInput {
                state: Some(R2WindowStateFilter {
                    in_list: Some(vec![WindowStatus::Expired, WindowStatus::Open]),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let page = EntityQuery::<R2Window, DefaultBackend>::new()
                .filter_with_entity_matching(&filter)
                .fetch_authorized_page_with_clock(
                    db,
                    Some(ctx),
                    None,
                    AuthorizedPageRequest::new(binding)
                        .after(after)
                        .limit(limit)
                        .with_pinned_clock(now),
                )
                .await?;
            let continuation = page.page_info.continuation.clone();
            Ok(PinnedWindowPageOutput {
                nodes: page.pinned_nodes(),
                continuation,
            })
        }

        async fn pinned_projects_page(
            &self,
            ctx: &Context<'_>,
            where_input: Option<R2ProjectWhereInput>,
            after: Option<String>,
            limit: Option<i64>,
        ) -> graphql_orm::async_graphql::Result<PinnedProjectPageOutput> {
            let db = graphql_orm::db::request_database::<DefaultBackend>(ctx)?;
            let now = require_policy_clock(ctx)?;
            let binding = AuthorizedPageBinding::builder()
                .component("endpoint", "pinned_projects")
                .build()
                .map_err(|e| e.into_graphql_error())?;
            let mut query = EntityQuery::<R2Project, DefaultBackend>::new();
            if let Some(mut filter) = where_input {
                filter
                    .__gom_prepare_read(ctx, 0, &mut RelationFilterBudget::new())
                    .await?;
                query = query.filter_with_entity_matching(&filter);
            }
            let page = query
                .fetch_authorized_page_with_clock(
                    db,
                    Some(ctx),
                    None,
                    AuthorizedPageRequest::new(binding)
                        .after(after)
                        .limit(limit)
                        .with_pinned_clock(now),
                )
                .await?;
            let continuation = page.page_info.continuation.clone();
            Ok(PinnedProjectPageOutput {
                nodes: page.pinned_nodes(),
                continuation,
            })
        }

        async fn live_window(
            &self,
            ctx: &Context<'_>,
            id: String,
        ) -> graphql_orm::async_graphql::Result<Option<R2Window>> {
            let db = graphql_orm::db::request_database::<DefaultBackend>(ctx)?;
            let filter = R2WindowWhereInput {
                id: Some(StringFilter {
                    eq: Some(id),
                    ..Default::default()
                }),
                ..Default::default()
            };
            EntityQuery::<R2Window, DefaultBackend>::new()
                .filter(&filter)
                .fetch_one(db)
                .await
                .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)
        }
    }

    #[cfg(feature = "sqlite")]
    schema_roots! {
        backend: "sqlite",
        auth: "none",
        query_custom_ops: [PinnedClockCustomOps],
        entities: [R2Project, R2Window, R2WindowNote, R2Secret, R2ParityItem],
    }
    #[cfg(feature = "postgres")]
    schema_roots! {
        backend: "postgres",
        auth: "none",
        query_custom_ops: [PinnedClockCustomOps],
        entities: [R2Project, R2Window, R2WindowNote, R2Secret, R2ParityItem],
    }
    #[cfg(feature = "mssql")]
    schema_roots! {
        backend: "mssql",
        schema_policy: "external_writable",
        auth: "none",
        query_custom_ops: [PinnedClockCustomOps],
        entities: [R2Project, R2Window, R2WindowNote, R2Secret, R2ParityItem],
    }
}

#[derive(Clone, Default)]
struct R2Authority {
    deny_cancelled_at: Arc<AtomicBool>,
}

impl FieldPolicy for R2Authority {
    fn can_read_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        key: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(key != Some("r2.cancelled_at") || !self.deny_cancelled_at.load(Ordering::SeqCst))
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        key: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(key != Some("r2.cancelled_at") || !self.deny_cancelled_at.load(Ordering::SeqCst))
        })
    }
}

async fn setup_r2_db(label: &str) -> Result<(Database, FixtureOwner), Box<dyn std::error::Error>> {
    let _ = label;
    #[cfg(feature = "sqlite")]
    let (db, owner) = (
        Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?,
        FixtureOwner,
    );
    #[cfg(feature = "postgres")]
    let (db, owner) = {
        let owner = FixtureOwner::start(label)?;
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&owner.url)
            .await?;
        (Database::new(pool), owner)
    };
    #[cfg(feature = "mssql")]
    let (db, owner) = {
        let owner = FixtureOwner::start().await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        (
            Database::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build(),
            owner,
        )
    };
    let keys = AuthorizedPageKeys::new("k1", PAGE_KEY)?;
    let page_cfg = AuthorizedPageConfig::new(keys, 2, 16)?
        .with_max_page_size(10)?
        .with_cursor_ttl(Duration::from_secs(60))?;
    Ok((db.with_authorized_page_config(page_cfg), owner))
}

/// Finding 4 (P10) + Nit 2: derived scalars inherit the strictest source
/// classification, NeverExport, and `sensitive` flag, and derived filters
/// bound SQL Server total parameters under 2,000 (INVALID_INPUT).
#[test]
fn derived_scalar_classification_and_parameter_bounds() {
    use round2_schema::{R2Secret, R2WindowStateFilter, WindowStatus};

    let meta = <R2Secret as Entity>::graphql_semantic_metadata().expect("semantic metadata");
    let has_token = meta
        .fields
        .iter()
        .find(|f| f.field_name == "hasToken")
        .expect("hasToken derived field");
    assert_eq!(
        has_token.classification,
        GraphqlSemanticClassification::Secret,
        "derived scalar over sensitive source must inherit Secret classification"
    );
    assert_eq!(
        has_token.export,
        GraphqlSemanticExport::NeverExport,
        "derived scalar over sensitive source must inherit NeverExport"
    );

    let tier_summary = meta
        .fields
        .iter()
        .find(|f| f.field_name == "tierSummary")
        .expect("tierSummary derived field");
    assert_eq!(
        tier_summary.classification,
        GraphqlSemanticClassification::Restricted,
        "derived scalar over restricted + confidential sources must inherit Restricted"
    );
    assert_eq!(tier_summary.export, GraphqlSemanticExport::Exportable);

    let code_present = meta
        .fields
        .iter()
        .find(|f| f.field_name == "codePresent")
        .expect("codePresent derived field");
    assert_eq!(
        code_present.export,
        GraphqlSemanticExport::NeverExport,
        "derived scalar over non_exportable source must inherit NeverExport"
    );

    let repo_policy = <R2Secret as Entity>::repository_field_policies()
        .iter()
        .find(|f| f.api_name == "hasToken")
        .expect("hasToken repository field policy");
    assert!(
        repo_policy.sensitive,
        "derived scalar over sensitive source must mark RepositoryFieldPolicyDef.sensitive"
    );

    // Nit 2: 1000 in_list + 1000 not_in + eq + ne + 4 * expr_binds exceeds SQL Server's 2,000 bind budget.
    let huge = R2WindowStateFilter {
        eq: Some(WindowStatus::Open),
        ne: Some(WindowStatus::Cancelled),
        in_list: Some(vec![WindowStatus::Open; 1000]),
        not_in: Some(vec![WindowStatus::Expired; 1000]),
    };
    if DefaultBackend::DIALECT == DatabaseBackend::Mssql {
        let err = huge
            .validate()
            .expect_err("MSSQL must refuse derived filter exceeding 2,000 parameters");
        let gql = graphql_orm::graphql::errors::graphql_error_from_sqlx(err);
        assert_eq!(
            gql.extensions.as_ref().and_then(|e| e.get("code")),
            Some(&graphql_orm::async_graphql::Value::String(
                "INVALID_INPUT".into()
            ))
        );
    } else {
        assert!(huge.validate().is_ok());
    }
}

/// Findings 1, 2, 3, 6, 7 + verified-OK probes (P1–P9b) + Nit 2 live MSSQL check.
#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "starts disposable PostgreSQL")]
#[cfg_attr(feature = "mssql", ignore = "starts disposable SQL Server")]
async fn derived_scalar_relation_and_pinned_clock_regressions()
-> Result<(), Box<dyn std::error::Error>> {
    use round2_schema::*;

    let (mut db, mut owner) = setup_r2_db("derived-scalar-r2-rel").await?;
    for sql in [
        "CREATE TABLE r2_projects (id VARCHAR(64) PRIMARY KEY)",
        "CREATE TABLE r2_windows (\
            id VARCHAR(64) PRIMARY KEY, \
            project_id VARCHAR(64) NOT NULL, \
            expires_at BIGINT NOT NULL, \
            cancelled_at BIGINT NULL\
        )",
        "INSERT INTO r2_projects (id) VALUES ('p1'), ('p2')",
        // At T1 = 1_700_000_100:
        //   a-open      (p1): Open (expires at 1_700_000_200)
        //   b-expired   (p1): Expired (expires at 1_700_000_090)
        //   c-cancelled (p1): Cancelled (cancelled at 1_700_000_095)
        //   d-open      (p2): Open (expires at 1_700_000_210)
        "INSERT INTO r2_windows VALUES ('a-open', 'p1', 1700000200, NULL)",
        "INSERT INTO r2_windows VALUES ('b-expired', 'p1', 1700000090, NULL)",
        "INSERT INTO r2_windows VALUES ('c-cancelled', 'p1', 1700000600, 1700000095)",
        "INSERT INTO r2_windows VALUES ('d-open', 'p2', 1700000210, NULL)",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), sql, &[]).await?;
    }
    let authority = R2Authority::default();
    db.set_field_policy(authority.clone());
    let schema = schema_builder(db).finish();

    let t1 = PolicyClock::from_unix_seconds(1_700_000_100)?;
    let run = |q: &str, clock: Option<PolicyClock>| {
        let schema = &schema;
        let mut req = Request::new(q);
        if let Some(c) = clock {
            req = req.data(c);
        }
        async move { schema.execute(req).await }
    };

    // P1 (Finding 3): relation-field `where` on a clock-dependent derived scalar.
    let p1 = run(
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { id windows(where: { state: { eq: OPEN } }) { edges { node { id state } } } } } } }"#,
        Some(t1),
    )
    .await;
    assert!(p1.errors.is_empty(), "P1 failed: {:?}", p1.errors);
    let p1_ids: Vec<String> =
        p1.data.into_json()?["r2Projects"]["edges"][0]["node"]["windows"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["node"]["id"].as_str().unwrap().to_owned())
            .collect();
    assert_eq!(p1_ids, vec!["a-open"]);

    // P1 without clock must fail closed with AUTHORIZATION_MISCONFIGURED.
    let p1_no_clock = run(
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { windows(where: { state: { eq: OPEN } }) { edges { node { id } } } } } } }"#,
        None,
    )
    .await;
    assert_eq!(
        error_code(&p1_no_clock).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );

    // P2b (Finding 1): relation-field `orderBy` on non-clock derived scalar via batched loader.
    let p2b = run(
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { id windows(orderBy: { liveness: ASC }) { edges { node { id liveness } } } } } } }"#,
        Some(t1),
    )
    .await;
    assert!(p2b.errors.is_empty(), "P2b failed: {:?}", p2b.errors);
    let p2b_ids: Vec<String> =
        p2b.data.into_json()?["r2Projects"]["edges"][0]["node"]["windows"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["node"]["id"].as_str().unwrap().to_owned())
            .collect();
    assert_eq!(p2b_ids, vec!["c-cancelled", "a-open", "b-expired"]);

    // P2f (Finding 1): bind alignment with OR + inList + derived orderBy on batched relation path.
    let mut p2f_counts = Vec::new();
    for lits in [r#"["x", "zz"]"#, r#"["x", "p1"]"#] {
        let q = format!(
            r#"{{ r2Projects(where: {{ id: {{ eq: "p1" }} }}) {{ edges {{ node {{ windows(where: {{ or: [{{ cancelledAt: {{ isNull: true }} }}, {{ id: {{ inList: {lits} }} }}] }}, orderBy: {{ liveness: ASC }}) {{ edges {{ node {{ id }} }} }} }} }} }} }}"#
        );
        let r = run(&q, Some(t1)).await;
        assert!(r.errors.is_empty(), "P2f failed: {:?}", r.errors);
        p2f_counts.push(
            r.data.into_json()?["r2Projects"]["edges"][0]["node"]["windows"]["edges"]
                .as_array()
                .unwrap()
                .len(),
        );
    }
    assert_eq!(p2f_counts, vec![2, 2]);

    // P2d & P2e (controls): root order and relation where on non-clock derived scalar.
    let p2d = run(
        r#"{ r2Windows(orderBy: [{ liveness: ASC }]) { edges { node { id liveness } } } }"#,
        Some(t1),
    )
    .await;
    assert!(p2d.errors.is_empty(), "{:?}", p2d.errors);
    assert_eq!(
        p2d.data.into_json()?["r2Windows"]["edges"][0]["node"]["id"],
        "c-cancelled"
    );
    let p2e = run(
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { windows(where: { liveness: { eq: "dead" } }) { edges { node { id } } } } } } }"#,
        Some(t1),
    )
    .await;
    assert!(p2e.errors.is_empty(), "{:?}", p2e.errors);
    assert_eq!(
        p2e.data.into_json()?["r2Projects"]["edges"][0]["node"]["windows"]["edges"][0]["node"]["id"],
        "c-cancelled"
    );

    // P2 & P2c (Finding 2): relation-field `orderBy` on clock-dependent derived scalar (ASC & DESC)
    // including paginated multi-parent batching.
    let p2_desc = run(
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { id windows(orderBy: { state: DESC }) { edges { node { id state } } } } } } }"#,
        Some(t1),
    )
    .await;
    assert!(p2_desc.errors.is_empty(), "P2 failed: {:?}", p2_desc.errors);
    let p2_desc_states: Vec<String> =
        p2_desc.data.into_json()?["r2Projects"]["edges"][0]["node"]["windows"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["node"]["state"].as_str().unwrap().to_owned())
            .collect();
    assert_eq!(p2_desc_states, vec!["OPEN", "EXPIRED", "CANCELLED"]);

    let p2c_asc = run(
        r#"{ r2Projects(orderBy: [{ id: ASC }]) { edges { node { id windows(orderBy: { state: ASC }, page: { limit: 2, offset: 0 }) { edges { node { id state } } pageInfo { hasNextPage } } } } } }"#,
        Some(t1),
    )
    .await;
    assert!(
        p2c_asc.errors.is_empty(),
        "P2c failed: {:?}",
        p2c_asc.errors
    );
    let p2c_json = p2c_asc.data.into_json()?;
    let p1_states: Vec<String> = p2c_json["r2Projects"]["edges"][0]["node"]["windows"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["node"]["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(p1_states, vec!["CANCELLED", "EXPIRED"]);
    assert_eq!(
        p2c_json["r2Projects"]["edges"][0]["node"]["windows"]["pageInfo"]["hasNextPage"],
        true
    );
    assert_eq!(
        p2c_json["r2Projects"]["edges"][1]["node"]["windows"]["edges"][0]["node"]["id"],
        "d-open"
    );

    // P8 (Finding 2): relation-field `orderBy` on clock-dependent derived scalar WITHOUT clock fails closed.
    let p8 = run(
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { id windows(orderBy: { state: DESC }) { edges { node { id } } } } } } }"#,
        None,
    )
    .await;
    assert_eq!(
        error_code(&p8).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED"),
        "P8 must fail closed without PolicyClock: {:?}",
        p8.errors
    );

    // P3, P4, P9: source-column read policy denied -> FORBIDDEN across nested/relation/aggregate/keyset.
    authority.deny_cancelled_at.store(true, Ordering::SeqCst);
    for q in [
        r#"{ r2Projects(where: { windows: [{ state: { eq: CANCELLED } }] }) { edges { node { id } } } }"#,
        r#"{ r2Projects(where: { windows: [{ liveness: { eq: "dead" } }] }) { edges { node { id } } } }"#,
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { windows(where: { liveness: { eq: "dead" } }) { edges { node { id } } } } } } }"#,
        r#"{ r2Projects(where: { id: { eq: "p1" } }) { edges { node { windows(orderBy: { liveness: ASC }) { edges { node { id } } } } } } }"#,
        r#"{ rows: r2WindowsAggregate(where: { liveness: { eq: "dead" } }, groupBy: [], metrics: [{ operator: COUNT }], groupLimit: 1) { metrics { value } } }"#,
        r#"{ r2WindowsKeyset(orderBy: [{ state: ASC }], page: { limit: 2 }) { edges { cursor node { id } } } }"#,
        r#"{ r2WindowsKeyset(page: { limit: 2 }) { edges { cursor node { id } } } }"#,
    ] {
        let r = run(q, Some(t1)).await;
        assert_eq!(
            error_code(&r).as_deref(),
            Some("FORBIDDEN"),
            "expected FORBIDDEN for {q}, got {:?}",
            r.errors
        );
    }
    authority.deny_cancelled_at.store(false, Ordering::SeqCst);

    // P5, P6, P7: aggregate with clock, aggregate without clock under `not`, root without clock under `not`.
    let p5 = run(
        r#"{ rows: r2WindowsAggregate(where: { state: { eq: OPEN } }, groupBy: [], metrics: [{ operator: COUNT }], groupLimit: 1) { metrics { value } } }"#,
        Some(t1),
    )
    .await;
    assert!(p5.errors.is_empty(), "{:?}", p5.errors);
    assert_eq!(p5.data.into_json()?["rows"][0]["metrics"][0]["value"], "2");
    for q in [
        r#"{ rows: r2WindowsAggregate(where: { not: { state: { eq: OPEN } } }, groupBy: [], metrics: [{ operator: COUNT }], groupLimit: 1) { metrics { value } } }"#,
        r#"{ r2Windows(where: { not: { state: { eq: OPEN } } }) { edges { node { id } } } }"#,
    ] {
        let r = run(q, None).await;
        assert_eq!(
            error_code(&r).as_deref(),
            Some("AUTHORIZATION_MISCONFIGURED")
        );
    }

    // P9b (Finding 6): unsigned gomk1 cursor refuses +1s clock shift with CURSOR_INVALID.
    let p9b_1 = run(
        r#"{ r2WindowsKeyset(page: { limit: 1 }) { edges { cursor node { id state } } pageInfo { endCursor hasNextPage } } }"#,
        Some(t1),
    )
    .await;
    assert!(p9b_1.errors.is_empty(), "{:?}", p9b_1.errors);
    let cursor_1 = p9b_1.data.into_json()?["r2WindowsKeyset"]["pageInfo"]["endCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let t1_plus = PolicyClock::from_unix_seconds(1_700_000_101)?;
    let p9b_2 = run(
        &format!(
            r#"{{ r2WindowsKeyset(page: {{ limit: 1, after: "{cursor_1}" }}) {{ edges {{ node {{ id state }} }} }} }}"#
        ),
        Some(t1_plus),
    )
    .await;
    assert_eq!(error_code(&p9b_2).as_deref(), Some("CURSOR_INVALID"));

    // Finding 7: Pinned-clock page consistency for BOTH GraphQL output getters (via PinnedClockNode)
    // AND nested related-row filters (re-evaluated at the verified pinned clock on page 2).
    // At T_pin = 1_700_000_195, a-open (expires 200) is OPEN.
    // At T_later = 1_700_000_205 (+10s, within 60s TTL), a-open is EXPIRED under the request clock.
    let t_pin = PolicyClock::from_unix_seconds(1_700_000_195)?;
    let t_later = PolicyClock::from_unix_seconds(1_700_000_205)?;

    // 7a. PinnedClockNode output getter vs sibling live field in the SAME GraphQL request.
    let pin_w1 = run(
        r#"{ pinnedWindowsPage(limit: 1) { nodes { id state } continuation } }"#,
        Some(t_pin),
    )
    .await;
    assert!(pin_w1.errors.is_empty(), "{:?}", pin_w1.errors);
    let pin_w1_json = pin_w1.data.into_json()?;
    assert_eq!(
        pin_w1_json["pinnedWindowsPage"]["nodes"][0]["id"],
        "b-expired"
    );
    let win_cursor = pin_w1_json["pinnedWindowsPage"]["continuation"]
        .as_str()
        .unwrap()
        .to_owned();

    // Page 2 runs at T_later: pinnedWindowsPage node `a-open` MUST display OPEN (at T_pin),
    // while sibling `liveWindow(id: "a-open")` in the same request sees T_later (EXPIRED)!
    let pin_w2 = run(
        &format!(
            r#"{{
                pinnedWindowsPage(after: "{win_cursor}", limit: 2) {{
                    nodes {{ id state }}
                }}
                liveWindow(id: "a-open") {{ id state }}
            }}"#
        ),
        Some(t_later),
    )
    .await;
    assert!(pin_w2.errors.is_empty(), "7a failed: {:?}", pin_w2.errors);
    let pin_w2_json = pin_w2.data.into_json()?;
    assert_eq!(pin_w2_json["pinnedWindowsPage"]["nodes"][0]["id"], "a-open");
    assert_eq!(
        pin_w2_json["pinnedWindowsPage"]["nodes"][0]["state"], "OPEN",
        "PinnedClockNode must evaluate derived scalar getter at pinned T_pin, not request T_later"
    );
    assert_eq!(
        pin_w2_json["liveWindow"]["state"], "EXPIRED",
        "sibling field outside PinnedClockNode must keep request clock T_later"
    );

    // 7b. Nested related-row filter on a pinned-clock page (`windows: [{ state: { eq: OPEN } }]`).
    // At T_pin = 1_700_000_195, both p1 (a-open, expires 200) and p2 (d-open, expires 210) match.
    // Page 1 (limit 1) returns p1 and seals T_pin into the gomp2 continuation cursor.
    let pin_p1 = run(
        r#"{ pinnedProjectsPage(whereInput: { windows: [{ state: { eq: OPEN } }] }, limit: 1) { nodes { id windows(where: { state: { eq: OPEN } }) { edges { node { id state } } } } continuation } }"#,
        Some(t_pin),
    )
    .await;
    assert!(
        pin_p1.errors.is_empty(),
        "7b page 1 failed: {:?}",
        pin_p1.errors
    );
    let pin_p1_json = pin_p1.data.into_json()?;
    assert_eq!(pin_p1_json["pinnedProjectsPage"]["nodes"][0]["id"], "p1");
    let proj_cursor = pin_p1_json["pinnedProjectsPage"]["continuation"]
        .as_str()
        .unwrap()
        .to_owned();

    // At t_later_p2 = 1_700_000_215 (+20s, within 60s TTL), BOTH a-open (200) AND d-open (210)
    // have expired under the request clock, so without pinned-clock rebinding on nested related-row
    // filters page 2 would return `[]`! With rebinding, page 2 returns `p2` AND its child
    // `windows(where: { state: { eq: OPEN } })` sees T_pin and returns `d-open` as `OPEN`!
    let t_later_p2 = PolicyClock::from_unix_seconds(1_700_000_215)?;
    let pin_p2 = run(
        &format!(
            r#"{{ pinnedProjectsPage(whereInput: {{ windows: [{{ state: {{ eq: OPEN }} }}] }}, after: "{proj_cursor}", limit: 1) {{ nodes {{ id windows(where: {{ state: {{ eq: OPEN }} }}) {{ edges {{ node {{ id state }} }} }} }} }} }}"#
        ),
        Some(t_later_p2),
    )
    .await;
    assert!(
        pin_p2.errors.is_empty(),
        "7b page 2 failed: {:?}",
        pin_p2.errors
    );
    let pin_p2_json = pin_p2.data.into_json()?;
    let pin_p2_nodes = pin_p2_json["pinnedProjectsPage"]["nodes"]
        .as_array()
        .unwrap();
    assert_eq!(
        pin_p2_nodes.len(),
        1,
        "nested related-row filter on pinned page 2 must re-evaluate at pinned T_pin, not request T_later"
    );
    assert_eq!(pin_p2_nodes[0]["id"], "p2");
    assert_eq!(
        pin_p2_nodes[0]["windows"]["edges"][0]["node"]["id"],
        "d-open"
    );
    assert_eq!(
        pin_p2_nodes[0]["windows"]["edges"][0]["node"]["state"],
        "OPEN"
    );

    // Nit 2 live GraphQL check on SQL Server: > 2,000 total parameters returns INVALID_INPUT, not a driver error.
    #[cfg(feature = "mssql")]
    {
        let ones = vec!["OPEN"; 1000].join(", ");
        let twos = vec!["EXPIRED"; 1000].join(", ");
        let huge_q = format!(
            r#"{{ r2Windows(where: {{ state: {{ eq: OPEN, ne: CANCELLED, inList: [{ones}], notIn: [{twos}] }} }}) {{ edges {{ node {{ id }} }} }} }}"#
        );
        let huge_resp = run(&huge_q, Some(t1)).await;
        assert_eq!(
            error_code(&huge_resp).as_deref(),
            Some("INVALID_INPUT"),
            "SQL Server over-2000 derived filter must return INVALID_INPUT: {:?}",
            huge_resp.errors
        );
    }

    owner.cleanup()?;
    Ok(())
}

/// Finding 5: SQL vs Rust parity for String (case, trailing spaces, binary/C ordering)
/// and temporal (`DateText` mixed ISO-8601/RFC 3339 spellings + `DateTime<Utc>`) sources
/// across SQLite, owned PostgreSQL, and owned SQL Server.
#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "starts disposable PostgreSQL")]
#[cfg_attr(feature = "mssql", ignore = "starts disposable SQL Server")]
async fn derived_scalar_string_and_datetext_parity() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(any(feature = "postgres", feature = "mssql"))]
    use graphql_orm::chrono::{DateTime, Utc};
    use round2_schema::*;

    let (db, mut owner) = setup_r2_db("derived-scalar-r2-parity").await?;
    let ddl = match DefaultBackend::DIALECT {
        DatabaseBackend::Postgres => {
            if cfg!(feature = "time") {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL, \
                    expires_utc TIMESTAMPTZ NOT NULL, \
                    expires_offset TIMESTAMPTZ NOT NULL\
                )"
            } else {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL, \
                    expires_utc TIMESTAMPTZ NOT NULL\
                )"
            }
        }
        DatabaseBackend::Mssql => {
            if cfg!(feature = "time") {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code NVARCHAR(255) NULL, \
                    deadline_text NVARCHAR(64) NOT NULL, \
                    expires_utc DATETIME2(6) NOT NULL, \
                    expires_offset DATETIMEOFFSET(6) NOT NULL\
                )"
            } else {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code NVARCHAR(255) NULL, \
                    deadline_text NVARCHAR(64) NOT NULL, \
                    expires_utc DATETIME2(6) NOT NULL\
                )"
            }
        }
        _ => {
            if cfg!(feature = "time") {
                "CREATE TABLE r2_parity_items (\
                    id TEXT PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL, \
                    expires_offset TEXT NOT NULL\
                )"
            } else {
                "CREATE TABLE r2_parity_items (\
                    id TEXT PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL\
                )"
            }
        }
    };
    <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), ddl, &[]).await?;

    // Clock = 2026-01-01T00:00:00Z
    let clock = PolicyClock::parse_rfc3339("2026-01-01T00:00:00Z")?;
    let t_eq_z = "2026-01-01T00:00:00Z";
    let t_eq_us = "2026-01-01T00:00:00.000000Z";
    let t_eq_offset = "2026-01-01T01:00:00+01:00"; // same instant as 00:00:00Z!
    let t_before = "2025-12-31T23:59:59Z";
    let t_after = "2026-01-01T00:00:01Z";

    let seed: &[(&str, Option<&str>, &str, &str)] = &[
        ("01-closed-cap", Some("Closed"), t_eq_z, t_eq_z),
        ("02-closed-low", Some("closed"), t_eq_us, t_eq_us),
        ("03-a-plain", Some("a"), t_eq_offset, t_eq_offset),
        ("04-a-space", Some("a "), t_before, t_before),
        ("05-a-bang", Some("a!"), t_after, t_after),
        ("06-upper-b", Some("B"), t_after, t_after),
        ("07-lower-b", Some("b"), t_before, t_before),
        ("08-null-code", None, t_eq_z, t_eq_z),
    ];

    for &(id, code, deadline_text, utc_str) in seed {
        let code_val = match code {
            Some(s) => SqlValue::String(s.to_owned()),
            None => SqlValue::StringNull,
        };
        #[cfg(feature = "sqlite")]
        {
            let _ = utc_str;
            #[cfg(feature = "time")]
            {
                let odt = time::OffsetDateTime::parse(
                    utc_str,
                    &time::format_description::well_known::Rfc3339,
                )?;
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    "INSERT INTO r2_parity_items (id, code, deadline_text, expires_offset) VALUES (?, ?, ?, ?)",
                    &[
                        SqlValue::String(id.to_owned()),
                        code_val,
                        SqlValue::String(deadline_text.to_owned()),
                        SqlValue::from(odt),
                    ],
                )
                .await?;
            }
            #[cfg(not(feature = "time"))]
            {
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    "INSERT INTO r2_parity_items (id, code, deadline_text) VALUES (?, ?, ?)",
                    &[
                        SqlValue::String(id.to_owned()),
                        code_val,
                        SqlValue::String(deadline_text.to_owned()),
                    ],
                )
                .await?;
            }
        }
        #[cfg(any(feature = "postgres", feature = "mssql"))]
        {
            let dt: DateTime<Utc> = DateTime::parse_from_rfc3339(utc_str)?.to_utc();
            #[cfg(feature = "time")]
            {
                let odt = time::OffsetDateTime::parse(
                    utc_str,
                    &time::format_description::well_known::Rfc3339,
                )?;
                let insert_sql = match DefaultBackend::DIALECT {
                    DatabaseBackend::Postgres => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc, expires_offset) VALUES ($1, $2, $3, ($4)::timestamptz, $5)"
                    }
                    DatabaseBackend::Mssql => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc, expires_offset) VALUES (@P1, @P2, @P3, @P4, @P5)"
                    }
                    _ => unreachable!(),
                };
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    insert_sql,
                    &[
                        SqlValue::String(id.to_owned()),
                        code_val,
                        SqlValue::String(deadline_text.to_owned()),
                        SqlValue::from(dt),
                        SqlValue::from(odt),
                    ],
                )
                .await?;
            }
            #[cfg(not(feature = "time"))]
            {
                let insert_sql = match DefaultBackend::DIALECT {
                    DatabaseBackend::Postgres => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc) VALUES ($1, $2, $3, ($4)::timestamptz)"
                    }
                    DatabaseBackend::Mssql => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc) VALUES (@P1, @P2, @P3, @P4)"
                    }
                    _ => unreachable!(),
                };
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    insert_sql,
                    &[
                        SqlValue::String(id.to_owned()),
                        code_val,
                        SqlValue::String(deadline_text.to_owned()),
                        SqlValue::from(dt),
                    ],
                )
                .await?;
            }
        }
    }

    // Load all rows via ORM to get exact decoded Rust structs.
    let all_rows = EntityQuery::<R2ParityItem, DefaultBackend>::new()
        .default_order()
        .fetch_all(&db)
        .await?;
    assert_eq!(all_rows.len(), seed.len());

    // Sanity-check key Rust classifications that must hold on every backend:
    let by_id = |id: &str| all_rows.iter().find(|r| r.id == id).unwrap();
    assert_eq!(by_id("01-closed-cap").eval_code_bucket(), "exact_closed");
    assert_eq!(by_id("02-closed-low").eval_code_bucket(), "other");
    assert_eq!(by_id("03-a-plain").eval_code_bucket(), "exact_ab");
    assert_eq!(by_id("04-a-space").eval_code_bucket(), "other");
    assert_eq!(by_id("06-upper-b").eval_code_bucket(), "lt_a_space");
    assert_eq!(by_id("08-null-code").eval_code_bucket(), "null");

    assert_eq!(by_id("03-a-plain").eval_space_order(), "before_a_space");
    assert_eq!(by_id("04-a-space").eval_space_order(), "eq_a_space");
    assert_eq!(by_id("05-a-bang").eval_space_order(), "after_a_space");
    assert_eq!(by_id("06-upper-b").eval_space_order(), "before_a_space");
    assert_eq!(by_id("08-null-code").eval_space_order(), "z_null");

    assert_eq!(by_id("01-closed-cap").eval_deadline_state(clock), "due");
    assert_eq!(by_id("02-closed-low").eval_deadline_state(clock), "due");
    assert_eq!(by_id("03-a-plain").eval_deadline_state(clock), "due");
    assert_eq!(by_id("04-a-space").eval_deadline_state(clock), "due");
    assert_eq!(by_id("05-a-bang").eval_deadline_state(clock), "future");

    #[cfg(any(feature = "postgres", feature = "mssql"))]
    {
        assert_eq!(by_id("01-closed-cap").eval_chrono_state(clock), "due");
        assert_eq!(by_id("03-a-plain").eval_chrono_state(clock), "due");
        assert_eq!(by_id("05-a-bang").eval_chrono_state(clock), "future");
    }

    let schema = schema_builder(db).finish();

    // 1. SQL `where` == Rust `eval_*` for EVERY bucket of EVERY derived scalar!
    for bucket in ["null", "exact_closed", "exact_ab", "lt_a_space", "other"] {
        let mut expected: Vec<String> = all_rows
            .iter()
            .filter(|r| r.eval_code_bucket() == bucket)
            .map(|r| r.id.clone())
            .collect();
        expected.sort();
        let resp = schema
            .execute(
                Request::new(format!(
                    r#"{{ r2ParityItems(where: {{ codeBucket: {{ eq: "{bucket}" }} }}, orderBy: [{{ id: ASC }}]) {{ edges {{ node {{ id codeBucket }} }} }} }}"#
                ))
                .data(clock),
            )
            .await;
        assert!(
            resp.errors.is_empty(),
            "codeBucket={bucket}: {:?}",
            resp.errors
        );
        let actual: Vec<String> = resp.data.into_json()?["r2ParityItems"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                assert_eq!(e["node"]["codeBucket"], bucket);
                e["node"]["id"].as_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(
            actual, expected,
            "SQL/Rust mismatch for codeBucket={bucket}"
        );
    }

    // String-valued derived scalar filter must also reject case/trailing-space mismatches on MSSQL.
    for non_match in ["EXACT_CLOSED", "exact_closed ", "DUE", "due "] {
        let resp = schema
            .execute(
                Request::new(format!(
                    r#"{{ r2ParityItems(where: {{ codeBucket: {{ eq: "{non_match}" }} }}) {{ edges {{ node {{ id }} }} }} }}"#
                ))
                .data(clock),
            )
            .await;
        assert!(resp.errors.is_empty(), "{:?}", resp.errors);
        assert!(
            resp.data.into_json()?["r2ParityItems"]["edges"]
                .as_array()
                .unwrap()
                .is_empty(),
            "exact string derived filter falsely matched `{non_match}`"
        );
    }

    for bucket in ["before_a_space", "eq_a_space", "after_a_space", "z_null"] {
        let mut expected: Vec<String> = all_rows
            .iter()
            .filter(|r| r.eval_space_order() == bucket)
            .map(|r| r.id.clone())
            .collect();
        expected.sort();
        let resp = schema
            .execute(
                Request::new(format!(
                    r#"{{ r2ParityItems(where: {{ spaceOrder: {{ eq: "{bucket}" }} }}, orderBy: [{{ id: ASC }}]) {{ edges {{ node {{ id spaceOrder }} }} }} }}"#
                ))
                .data(clock),
            )
            .await;
        assert!(
            resp.errors.is_empty(),
            "spaceOrder={bucket}: {:?}",
            resp.errors
        );
        let actual: Vec<String> = resp.data.into_json()?["r2ParityItems"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                assert_eq!(e["node"]["spaceOrder"], bucket);
                e["node"]["id"].as_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(
            actual, expected,
            "SQL/Rust mismatch for spaceOrder={bucket}"
        );
    }

    type ParityClockEval = fn(&R2ParityItem, PolicyClock) -> String;
    #[allow(unused_mut)]
    let mut temporal_checks: Vec<(&str, ParityClockEval)> =
        vec![("deadlineState", |r: &R2ParityItem, c: PolicyClock| {
            r.eval_deadline_state(c)
        })];
    #[cfg(any(feature = "postgres", feature = "mssql"))]
    temporal_checks.push(("chronoState", |r: &R2ParityItem, c: PolicyClock| {
        r.eval_chrono_state(c)
    }));
    #[cfg(feature = "time")]
    temporal_checks.push(("offsetState", |r: &R2ParityItem, c: PolicyClock| {
        r.eval_offset_state(c)
    }));
    for (field, eval_fn) in temporal_checks {
        for state in ["due", "future"] {
            let mut expected: Vec<String> = all_rows
                .iter()
                .filter(|r| eval_fn(r, clock) == state)
                .map(|r| r.id.clone())
                .collect();
            expected.sort();
            let resp = schema
                .execute(
                    Request::new(format!(
                        r#"{{ r2ParityItems(where: {{ {field}: {{ eq: "{state}" }} }}, orderBy: [{{ id: ASC }}]) {{ edges {{ node {{ id {field} }} }} }} }}"#
                    ))
                    .data(clock),
                )
                .await;
            assert!(resp.errors.is_empty(), "{field}={state}: {:?}", resp.errors);
            let actual: Vec<String> = resp.data.into_json()?["r2ParityItems"]["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| {
                    assert_eq!(e["node"][field], state);
                    e["node"]["id"].as_str().unwrap().to_owned()
                })
                .collect();
            assert_eq!(actual, expected, "SQL/Rust mismatch for {field}={state}");
        }
    }

    // 2. Keyset pagination over `code_bucket asc, id asc` visits every row in exact Rust order with zero skips/dups!
    let mut expected_order: Vec<(String, String)> = all_rows
        .iter()
        .map(|r| (r.eval_code_bucket(), r.id.clone()))
        .collect();
    expected_order.sort();
    let expected_ids: Vec<String> = expected_order.into_iter().map(|(_, id)| id).collect();

    let mut visited = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let after_arg = match &after {
            Some(c) => format!(r#", after: "{c}""#),
            None => String::new(),
        };
        let resp = schema
            .execute(
                Request::new(format!(
                    r#"{{ r2ParityItemsKeyset(page: {{ limit: 2{after_arg} }}) {{ edges {{ node {{ id codeBucket }} }} pageInfo {{ hasNextPage endCursor }} }} }}"#
                ))
                .data(clock),
            )
            .await;
        assert!(
            resp.errors.is_empty(),
            "keyset parity failed: {:?}",
            resp.errors
        );
        let json = resp.data.into_json()?;
        let edges = json["r2ParityItemsKeyset"]["edges"].as_array().unwrap();
        for e in edges {
            visited.push(e["node"]["id"].as_str().unwrap().to_owned());
        }
        if json["r2ParityItemsKeyset"]["pageInfo"]["hasNextPage"] == true {
            after = json["r2ParityItemsKeyset"]["pageInfo"]["endCursor"]
                .as_str()
                .map(ToOwned::to_owned);
        } else {
            break;
        }
    }
    assert_eq!(
        visited, expected_ids,
        "keyset traversal over string-derived scalar must match Rust order with zero skips or duplicates"
    );

    owner.cleanup()?;
    Ok(())
}

/// Round-3 Finding 1: DateText, DateTime<Utc>, and OffsetDateTime parity across
/// date-only, every offset spelling (+HH, +HHMM, +HH:MM, +HH:MM:00, UTC),
/// offset-less (evaluated as UTC even under a non-UTC PostgreSQL session
/// TimeZone), sub-millisecond clock vs fractional microseconds, and unparseable
/// stored text (yielding SQL NULL / Rust UNKNOWN -> ELSE, never a cast error).
#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "starts disposable PostgreSQL")]
#[cfg_attr(feature = "mssql", ignore = "starts disposable SQL Server")]
async fn derived_scalar_temporal_parity_shapes_subms_non_utc_and_unparseable()
-> Result<(), Box<dyn std::error::Error>> {
    #[cfg(any(feature = "postgres", feature = "mssql"))]
    use graphql_orm::chrono::{DateTime, Utc};
    use round2_schema::*;

    #[cfg(feature = "sqlite")]
    let (db, mut owner) = setup_r2_db("derived-scalar-r3-temporal").await?;
    #[cfg(feature = "mssql")]
    let (db, mut owner) = setup_r2_db("derived-scalar-r3-temporal").await?;
    #[cfg(feature = "postgres")]
    let (db, mut owner) = {
        use graphql_orm::sqlx::Executor as _;
        let owner = FixtureOwner::start("derived-scalar-r3-temporal")?;
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    conn.execute("SET TIME ZONE 'America/New_York'").await?;
                    Ok(())
                })
            })
            .connect(&owner.url)
            .await?;
        let tz: String = graphql_orm::sqlx::query_scalar("SHOW TIME ZONE")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            tz, "America/New_York",
            "PostgreSQL test session must run under a non-UTC TimeZone"
        );
        (Database::new(pool), owner)
    };

    let ddl = match DefaultBackend::DIALECT {
        DatabaseBackend::Postgres => {
            if cfg!(feature = "time") {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL, \
                    expires_utc TIMESTAMPTZ NOT NULL, \
                    expires_offset TIMESTAMPTZ NOT NULL\
                )"
            } else {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL, \
                    expires_utc TIMESTAMPTZ NOT NULL\
                )"
            }
        }
        DatabaseBackend::Mssql => {
            if cfg!(feature = "time") {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code NVARCHAR(255) NULL, \
                    deadline_text NVARCHAR(128) NOT NULL, \
                    expires_utc DATETIME2(6) NOT NULL, \
                    expires_offset DATETIMEOFFSET(6) NOT NULL\
                )"
            } else {
                "CREATE TABLE r2_parity_items (\
                    id VARCHAR(64) PRIMARY KEY, \
                    code NVARCHAR(255) NULL, \
                    deadline_text NVARCHAR(128) NOT NULL, \
                    expires_utc DATETIME2(6) NOT NULL\
                )"
            }
        }
        _ => {
            if cfg!(feature = "time") {
                "CREATE TABLE r2_parity_items (\
                    id TEXT PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL, \
                    expires_offset TEXT NOT NULL\
                )"
            } else {
                "CREATE TABLE r2_parity_items (\
                    id TEXT PRIMARY KEY, \
                    code TEXT NULL, \
                    deadline_text TEXT NOT NULL\
                )"
            }
        }
    };
    <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), ddl, &[]).await?;

    // Sub-millisecond clock: 2023-11-14T22:15:00.000400Z (T1 + 400us)
    let t1: i64 = 1_700_000_100;
    let clock = PolicyClock::from_unix_micros(t1 * 1_000_000 + 400)?;

    // (id, deadline_text, expires_utc_rfc3339, expected_deadline_state, expected_range_state, expected_chrono_state)
    let seed: &[(&str, &str, &str, &str, &str, &str)] = &[
        (
            "01-date-only",
            "2023-11-14",
            "2023-11-14T22:15:00.000350Z",
            "due",
            "due",
            "due",
        ),
        (
            "02-offset-hh-zero",
            "2023-11-14 22:15:00+00",
            "2023-11-14T22:15:00.000400Z",
            "due",
            "due",
            "due",
        ),
        (
            "03-offset-hh-pos",
            "2023-11-14T23:15:00+01",
            "2023-11-14T22:15:00.000450Z",
            "due",
            "due",
            "future",
        ),
        (
            "04-offset-hhmm-eq",
            "2023-11-14T23:15:00.000400+0100",
            "2023-11-14T22:15:00.000500Z",
            "due",
            "due",
            "future",
        ),
        (
            "05-offset-hhmm-after",
            "2023-11-14T16:45:00.000450-0530",
            "2023-11-15T00:15:00.000450+02:00",
            "future",
            "future",
            "future",
        ),
        (
            "06-offset-colon-before",
            "2023-11-14T23:15:00.000399+01:00",
            "2023-11-15T00:15:00.000400+02:00",
            "due",
            "due",
            "due",
        ),
        (
            "07-offset-hms-after",
            "2023-11-14 22:15:00.000450 +00:00:00",
            "2023-11-14T22:15:00.000450Z",
            "future",
            "future",
            "future",
        ),
        // Offset-less must be interpreted as UTC regardless of PostgreSQL session TimeZone (America/New_York = UTC-5)
        (
            "08-no-offset-due",
            "2023-11-14T22:15:00",
            "2023-11-14T22:15:00.000399Z",
            "due",
            "due",
            "due",
        ),
        (
            "09-no-offset-future",
            "2023-11-14 22:15:00.000450",
            "2023-11-14T22:15:00.000401Z",
            "future",
            "future",
            "future",
        ),
        (
            "10-utc-suffix",
            "2023-11-14 22:15:00.000400 UTC",
            "2023-11-14T22:15:00.000400Z",
            "due",
            "due",
            "due",
        ),
        // Sub-millisecond SQLite boundary cases (+450us, +500us, +400999ns truncated to +400us)
        (
            "11-subms-450us",
            "2023-11-14T22:15:00.000450Z",
            "2023-11-14T22:15:00.000450Z",
            "future",
            "future",
            "future",
        ),
        (
            "12-subms-500us",
            "2023-11-14T22:15:00.000500Z",
            "2023-11-14T22:15:00.000500Z",
            "future",
            "future",
            "future",
        ),
        (
            "13-subus-trunc",
            "2023-11-14T22:15:00.000400999Z",
            "2023-11-14T22:15:00.000400Z",
            "due",
            "due",
            "due",
        ),
        // Unparseable stored text: SQL yields NULL, Rust yields UNKNOWN -> ELSE ('future'/'unknown'), never a query error
        (
            "14-bad-text",
            "not-a-date",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "15-bad-cal",
            "2023-02-30",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "16-empty",
            "",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        // Round-4 Finding 1: full-width suffixes and punctuation must yield NULL/UNKNOWN on SQL Server
        (
            "17-fullwidth-z",
            "2023-11-14T22:15:00\u{FF3A}",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "18-fullwidth-z-lower",
            "2023-11-14T22:15:00\u{FF5A}",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "19-fullwidth-utc",
            "2023-11-14 22:15:00 \u{FF35}\u{FF34}\u{FF23}",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "20-fullwidth-dot",
            "2023-11-14T22:15:00\u{FF0E}123Z",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        // Round-4 Finding 2: UTC instants outside 0001..=9999 must yield NULL/UNKNOWN on SQLite and PostgreSQL
        (
            "21-year-0001-underflow",
            "0001-01-01T00:00:00+05:00",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "22-year-0001-min-valid",
            "0001-01-01T05:00:00+05:00",
            "2023-11-14T22:15:00.000400Z",
            "due",
            "due",
            "due",
        ),
        (
            "23-year-9999-overflow",
            "9999-12-31T23:59:59-05:00",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "unknown",
            "due",
        ),
        (
            "24-year-9999-max-valid",
            "9999-12-31T18:59:59.999999-05:00",
            "2023-11-14T22:15:00.000400Z",
            "future",
            "future",
            "due",
        ),
    ];

    for &(id, deadline_text, utc_str, _, _, _) in seed {
        #[cfg(feature = "sqlite")]
        {
            let _ = utc_str;
            #[cfg(feature = "time")]
            {
                let odt = time::OffsetDateTime::parse(
                    utc_str,
                    &time::format_description::well_known::Rfc3339,
                )?;
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    "INSERT INTO r2_parity_items (id, code, deadline_text, expires_offset) VALUES (?, ?, ?, ?)",
                    &[
                        SqlValue::String(id.to_owned()),
                        SqlValue::StringNull,
                        SqlValue::String(deadline_text.to_owned()),
                        SqlValue::from(odt),
                    ],
                )
                .await?;
            }
            #[cfg(not(feature = "time"))]
            {
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    "INSERT INTO r2_parity_items (id, code, deadline_text) VALUES (?, ?, ?)",
                    &[
                        SqlValue::String(id.to_owned()),
                        SqlValue::StringNull,
                        SqlValue::String(deadline_text.to_owned()),
                    ],
                )
                .await?;
            }
        }
        #[cfg(any(feature = "postgres", feature = "mssql"))]
        {
            let dt: DateTime<Utc> = DateTime::parse_from_rfc3339(utc_str)?.to_utc();
            #[cfg(feature = "time")]
            {
                let odt = time::OffsetDateTime::parse(
                    utc_str,
                    &time::format_description::well_known::Rfc3339,
                )?;
                let insert_sql = match DefaultBackend::DIALECT {
                    DatabaseBackend::Postgres => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc, expires_offset) VALUES ($1, $2, $3, ($4)::timestamptz, $5)"
                    }
                    DatabaseBackend::Mssql => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc, expires_offset) VALUES (@P1, @P2, @P3, @P4, @P5)"
                    }
                    _ => unreachable!(),
                };
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    insert_sql,
                    &[
                        SqlValue::String(id.to_owned()),
                        SqlValue::StringNull,
                        SqlValue::String(deadline_text.to_owned()),
                        SqlValue::from(dt),
                        SqlValue::from(odt),
                    ],
                )
                .await?;
            }
            #[cfg(not(feature = "time"))]
            {
                let insert_sql = match DefaultBackend::DIALECT {
                    DatabaseBackend::Postgres => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc) VALUES ($1, $2, $3, ($4)::timestamptz)"
                    }
                    DatabaseBackend::Mssql => {
                        "INSERT INTO r2_parity_items (id, code, deadline_text, expires_utc) VALUES (@P1, @P2, @P3, @P4)"
                    }
                    _ => unreachable!(),
                };
                <DefaultBackend as WriteBackend>::execute_with_binds(
                    db.pool(),
                    insert_sql,
                    &[
                        SqlValue::String(id.to_owned()),
                        SqlValue::StringNull,
                        SqlValue::String(deadline_text.to_owned()),
                        SqlValue::from(dt),
                    ],
                )
                .await?;
            }
        }
    }

    let all_rows = EntityQuery::<R2ParityItem, DefaultBackend>::new()
        .default_order()
        .fetch_all(&db)
        .await?;
    assert_eq!(all_rows.len(), seed.len());

    // Verify expected Rust evaluator classification on every single seeded row.
    for &(id, _, _, exp_deadline, exp_range, exp_chrono) in seed {
        let _ = exp_chrono;
        let row = all_rows.iter().find(|r| r.id == id).unwrap();
        assert_eq!(
            row.eval_deadline_state(clock),
            exp_deadline,
            "Rust eval_deadline_state mismatch for {id}"
        );
        assert_eq!(
            row.eval_deadline_range_state(clock),
            exp_range,
            "Rust eval_deadline_range_state mismatch for {id}"
        );
        #[cfg(any(feature = "postgres", feature = "mssql"))]
        assert_eq!(
            row.eval_chrono_state(clock),
            exp_chrono,
            "Rust eval_chrono_state mismatch for {id}"
        );
        #[cfg(feature = "time")]
        assert_eq!(
            row.eval_offset_state(clock),
            exp_chrono,
            "Rust eval_offset_state mismatch for {id}"
        );
    }
    // Date-only literal comparison (`deadline_text <= '2023-11-14'`).
    assert_eq!(
        all_rows
            .iter()
            .find(|r| r.id == "01-date-only")
            .unwrap()
            .eval_deadline_literal_state(),
        "on_or_before"
    );
    assert_eq!(
        all_rows
            .iter()
            .find(|r| r.id == "14-bad-text")
            .unwrap()
            .eval_deadline_literal_state(),
        "after"
    );

    let schema = schema_builder(db).finish();

    type ParityEval = fn(&R2ParityItem, PolicyClock) -> String;
    #[allow(unused_mut)]
    let mut fields: Vec<(&str, &[&str], ParityEval)> = vec![
        ("deadlineState", &["due", "future"], |r, c| {
            r.eval_deadline_state(c)
        }),
        (
            "deadlineRangeState",
            &["due", "future", "unknown"],
            |r, c| r.eval_deadline_range_state(c),
        ),
        (
            "deadlineLiteralState",
            &["on_or_before", "after"],
            |r, _| r.eval_deadline_literal_state(),
        ),
    ];
    #[cfg(any(feature = "postgres", feature = "mssql"))]
    fields.push(("chronoState", &["due", "future"], |r, c| {
        r.eval_chrono_state(c)
    }));
    #[cfg(feature = "time")]
    fields.push(("offsetState", &["due", "future"], |r, c| {
        r.eval_offset_state(c)
    }));

    for (field, buckets, eval_fn) in fields {
        let mut total_seen = 0usize;
        for &bucket in buckets {
            let mut expected: Vec<String> = all_rows
                .iter()
                .filter(|r| eval_fn(r, clock) == bucket)
                .map(|r| r.id.clone())
                .collect();
            expected.sort();

            let resp = schema
                .execute(
                    Request::new(format!(
                        r#"{{ r2ParityItems(where: {{ {field}: {{ eq: "{bucket}" }} }}, orderBy: [{{ id: ASC }}]) {{ edges {{ node {{ id {field} }} }} }} }}"#
                    ))
                    .data(clock),
                )
                .await;
            assert!(
                resp.errors.is_empty(),
                "query failed for {field}={bucket}: {:?}",
                resp.errors
            );
            let actual: Vec<String> = resp.data.into_json()?["r2ParityItems"]["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| {
                    assert_eq!(
                        e["node"][field].as_str(),
                        Some(bucket),
                        "displayed {field} disagreed with SQL filter bucket {bucket} for row {}",
                        e["node"]["id"]
                    );
                    e["node"]["id"].as_str().unwrap().to_owned()
                })
                .collect();
            total_seen += actual.len();
            assert_eq!(
                actual, expected,
                "SQL filter set disagreed with Rust evaluator for {field}={bucket}"
            );
        }
        assert_eq!(
            total_seen,
            seed.len(),
            "{field} buckets must form an exact partition of all seeded rows"
        );
    }

    owner.cleanup()?;
    Ok(())
}

/// Round-3 Finding 2: SQL Server's 2,000-parameter cap applies ONLY to queries
/// carrying derived-scalar terms (leaving existing non-derived queries with
/// >2,000 binds unchanged, R8) AND is enforced on aggregate queries carrying
/// derived-scalar filters (returning INVALID_INPUT instead of a driver
/// INTERNAL_ERROR, R7 / R7b).
#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "starts disposable PostgreSQL")]
#[cfg_attr(feature = "mssql", ignore = "starts disposable SQL Server")]
async fn derived_scalar_mssql_bind_cap_scoping_and_aggregate()
-> Result<(), Box<dyn std::error::Error>> {
    use round2_schema::*;

    let (mut db, mut owner) = setup_r2_db("derived-scalar-r3-bindcap").await?;
    for stmt in [
        "CREATE TABLE r2_projects (id VARCHAR(64) PRIMARY KEY, name VARCHAR(64) NOT NULL)",
        "CREATE TABLE r2_windows (id VARCHAR(64) PRIMARY KEY, project_id VARCHAR(64) NOT NULL, expires_at BIGINT NOT NULL, cancelled_at BIGINT NULL)",
        "INSERT INTO r2_projects (id, name) VALUES ('p1', 'Alpha')",
        "INSERT INTO r2_windows (id, project_id, expires_at, cancelled_at) VALUES ('w1', 'p1', 2000, NULL)",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), stmt, &[]).await?;
    }
    db.set_field_policy(R2Authority::default());

    let clock = PolicyClock::from_unix_seconds(1_500)?;
    let schema = schema_builder(db).finish();
    let list_1000 = (0..1000)
        .map(|i| format!("\"v{i}\""))
        .collect::<Vec<_>>()
        .join(",");

    // R8: Non-derived root list query with 2,001 binds must succeed unchanged on all backends
    // (including SQL Server, where 2,001 is below SQL Server's 2,100 RPC limit).
    let r8_query = format!(
        r#"{{ r2Windows(where: {{ id: {{ inList: [{list_1000}] }}, projectId: {{ inList: [{list_1000}] }}, expiresAt: {{ gt: 0 }} }}) {{ edges {{ node {{ id }} }} }} }}"#
    );
    let r8 = schema.execute(Request::new(r8_query)).await;
    assert!(
        r8.errors.is_empty(),
        "R8 non-derived query with 2,001 binds must remain unaffected: {:?}",
        r8.errors
    );

    // R7: Derived filters exceeding 2,000 binds on root list, relation, and aggregate paths ->
    // INVALID_INPUT on SQL Server, success on SQLite/PostgreSQL.
    let derived_w = format!(
        "liveness: {{ inList: [{list_1000}] }}, state: {{ inList: [{}] }}",
        vec!["OPEN"; 1000].join(",")
    );
    for q in [
        format!(r#"{{ r2Windows(where: {{ {derived_w} }}) {{ edges {{ node {{ id }} }} }} }}"#),
        format!(
            r#"{{ r2Projects {{ edges {{ node {{ windows(where: {{ {derived_w} }}) {{ edges {{ node {{ id }} }} }} }} }} }} }}"#
        ),
        format!(
            r#"{{ r2WindowsAggregate(where: {{ {derived_w} }}, groupBy: [], metrics: [{{ operator: COUNT }}], groupLimit: 1) {{ metrics {{ value }} }} }}"#
        ),
    ] {
        let resp = schema.execute(Request::new(q.clone()).data(clock)).await;
        if DefaultBackend::DIALECT == DatabaseBackend::Mssql {
            assert_eq!(
                error_code(&resp).as_deref(),
                Some("INVALID_INPUT"),
                "R7 SQL Server over-2000 derived query must return INVALID_INPUT: {:?}",
                resp.errors
            );
        } else {
            assert!(
                resp.errors.is_empty(),
                "R7 unexpected error: {:?}",
                resp.errors
            );
        }
    }

    // R7b: Aggregate path with >2,098 total binds (regular list + two derived lists ~ 3,008 binds)
    // must return INVALID_INPUT (not INTERNAL_ERROR) on SQL Server, and succeed on SQLite/PostgreSQL.
    let r7b_query = format!(
        r#"{{ r2WindowsAggregate(where: {{ id: {{ inList: [{list_1000}] }}, {derived_w} }}, groupBy: [], metrics: [{{ operator: COUNT }}], groupLimit: 1) {{ metrics {{ value }} }} }}"#
    );
    let r7b = schema.execute(Request::new(r7b_query).data(clock)).await;
    if DefaultBackend::DIALECT == DatabaseBackend::Mssql {
        assert_eq!(
            error_code(&r7b).as_deref(),
            Some("INVALID_INPUT"),
            "R7b SQL Server over-2098 derived aggregate must return INVALID_INPUT, not driver INTERNAL_ERROR: {:?}",
            r7b.errors
        );
    } else {
        assert!(
            r7b.errors.is_empty(),
            "R7b unexpected error: {:?}",
            r7b.errors
        );
    }

    owner.cleanup()?;
    Ok(())
}

/// Round-3 Finding 3: Relation-field `where` continues to refuse nested
/// relation filters (as on main), while still binding PolicyClock for
/// clock-dependent derived scalar filters on the relation field itself.
#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "starts disposable PostgreSQL")]
#[cfg_attr(feature = "mssql", ignore = "starts disposable SQL Server")]
async fn relation_field_where_refuses_nested_relation_filter()
-> Result<(), Box<dyn std::error::Error>> {
    use round2_schema::*;

    let (mut db, mut owner) = setup_r2_db("derived-scalar-r3-relwhere").await?;
    for stmt in [
        "CREATE TABLE r2_projects (id VARCHAR(64) PRIMARY KEY, name VARCHAR(64) NOT NULL)",
        "CREATE TABLE r2_windows (id VARCHAR(64) PRIMARY KEY, project_id VARCHAR(64) NOT NULL, expires_at BIGINT NOT NULL, cancelled_at BIGINT NULL)",
        "CREATE TABLE r2_window_notes (id VARCHAR(64) PRIMARY KEY, window_id VARCHAR(64) NOT NULL)",
        "INSERT INTO r2_projects (id, name) VALUES ('p1', 'Alpha')",
        "INSERT INTO r2_windows (id, project_id, expires_at, cancelled_at) VALUES ('w1', 'p1', 2000, NULL)",
        "INSERT INTO r2_window_notes (id, window_id) VALUES ('n1', 'w1')",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), stmt, &[]).await?;
    }
    db.set_field_policy(R2Authority::default());

    let clock = PolicyClock::from_unix_seconds(1_500)?;
    let schema = schema_builder(db).finish();

    // Nested relation filter inside relation-field `where` must be refused.
    let nested = schema
        .execute(
            Request::new(
                r#"{ r2Projects { edges { node { id windows(where: { notes: [{ id: { eq: "n1" } }] }) { edges { node { id } } } } } } }"#,
            )
            .data(clock),
        )
        .await;
    assert_eq!(
        error_code(&nested).as_deref(),
        Some("INTERNAL_ERROR"),
        "nested relation filter inside relation-field `where` must be refused with INTERNAL_ERROR: {:?}",
        nested.errors
    );

    // Derived scalar filter directly on relation-field `where` still works.
    let direct_derived = schema
        .execute(
            Request::new(
                r#"{ r2Projects { edges { node { id windows(where: { state: { eq: OPEN } }) { edges { node { id state } } } } } } }"#,
            )
            .data(clock),
        )
        .await;
    assert!(
        direct_derived.errors.is_empty(),
        "direct derived scalar filter on relation-field `where` must still succeed: {:?}",
        direct_derived.errors
    );
    let edges =
        direct_derived.data.into_json()?["r2Projects"]["edges"][0]["node"]["windows"]["edges"]
            .as_array()
            .unwrap()
            .clone();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["node"]["id"], "w1");
    assert_eq!(edges[0]["node"]["state"], "OPEN");

    owner.cleanup()?;
    Ok(())
}
