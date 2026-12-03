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
                    deliveryWindowsKeyset(page: { first: 2, includeTotalCount: true }) {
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
                    deliveryWindowsKeyset(page: {{ after: "{dp1_end}", first: 2 }}) {{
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
    let back_page = schema
        .execute(
            Request::new(format!(
                r#"query {{
                    deliveryWindowsKeyset(page: {{ before: "{dp2_start}", last: 2 }}) {{
                        edges {{ node {{ id state }} }}
                        pageInfo {{ hasNextPage hasPreviousPage }}
                    }}
                }}"#
            ))
            .data(t1)
            .data(Tenant("tenant-a".into())),
        )
        .await;
    assert!(back_page.errors.is_empty(), "{:?}", back_page.errors);
    let bp = back_page.data.into_json()?;
    let bp_ids: Vec<&str> = bp["deliveryWindowsKeyset"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["node"]["id"].as_str().unwrap())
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
                        page: { first: 1, includeTotalCount: true }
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
                        page: {{ after: "{fp1_cursor}", first: 1 }}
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
