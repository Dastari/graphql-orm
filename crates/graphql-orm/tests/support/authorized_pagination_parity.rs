use graphql_orm::prelude::*;
use std::sync::{Arc, Mutex};
#[cfg(feature = "_mssql")]
type Backend = MssqlBackend;
#[cfg(not(feature = "_mssql"))]
type Backend = PostgresBackend;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "pagination_parity",
        plural = "PaginationParity",
        schema_policy = "external_read_only",
        keyset = "bucket asc nulls last, ordinal asc, id asc"
    )
)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(
        backend = "postgres",
        table = "pagination_parity",
        plural = "PaginationParity",
        schema_policy = "external_read_only",
        keyset = "bucket asc nulls last, ordinal asc, id asc"
    )
)]
struct ParityItem {
    #[primary_key]
    id: String,
    #[filterable(type = "number")]
    #[sortable]
    ordinal: i64,
    bucket: Option<i32>,
    #[filterable(type = "string")]
    owner: String,
}
struct Policy {
    complete: bool,
}
impl RowPolicy<Backend> for Policy {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database<Backend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            if !self.complete {
                return Ok(ReadVisibility::CallbackOnly);
            }
            Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                Backend,
                _,
            >(
                &ParityItemWhereInput {
                    owner: Some(StringFilter {
                        eq: Some("a".into()),
                        ..Default::default()
                    }),
                    ordinal: Some(IntFilter {
                        gte: Some(10),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )?))
        })
    }
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database<Backend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let row = row.downcast_ref::<ParityItem>().unwrap();
            Ok(row.owner == "a" && row.ordinal >= 20)
        })
    }
    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database<Backend>,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<(String, usize)>>>);
impl ReadQueryObserver for Capture {
    fn on_read(&self, sql: &str, rows: usize) {
        self.0.lock().unwrap().push((sql.into(), rows));
    }
}

pub async fn verify(mut db: Database<Backend>) {
    let capture = Capture::default();
    db = db
        .with_read_query_observer(capture.clone())
        .with_authorized_scan_config(AuthorizedScanConfig::new([9; 32], 4, 7));
    let grants = ReadPredicate::from_filter::<Backend, _>(&ParityGrantWhereInput {
        subject: Some(StringFilter {
            eq: Some("reader".into()),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    let related =
        ReadPredicate::related::<Backend, ParityItem, ParityGrant>(&[("owner", "owner")], grants)
            .unwrap();
    assert_eq!(
        EntityQuery::<ParityItem, Backend>::new()
            .with_read_visibility(&ReadVisibility::Complete(related))
            .unwrap()
            .count_with_auth(&db, None)
            .await
            .unwrap(),
        20
    );
    db.set_row_policy(Policy { complete: true });
    let filter = ParityItemWhereInput {
        ordinal: Some(IntFilter {
            lte: Some(30),
            ..Default::default()
        }),
        ..Default::default()
    };
    let page = ParityItem::keyset_page(
        &db,
        filter.clone(),
        KeysetPageInput {
            limit: Some(3),
            include_total_count: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(page.page_info.total_count, Some(11));
    assert_eq!(
        page.edges
            .iter()
            .map(|e| e.node.ordinal)
            .collect::<Vec<_>>(),
        [10, 12, 14]
    );
    let next = ParityItem::keyset_page(
        &db,
        filter,
        KeysetPageInput {
            limit: Some(3),
            after: page.page_info.end_cursor,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(next.edges[0].node.ordinal, 16);
    db.set_row_policy(Policy { complete: false });
    let mut after = None;
    let mut seen = Vec::new();
    for index in 0..30 {
        let page = ParityItem::authorized_scan(
            &db,
            ParityItemWhereInput::default(),
            AuthorizedScanInput {
                limit: Some(3),
                after,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        if index == 0 {
            assert!(page.nodes.is_empty());
            assert_eq!(page.page_info.status, ScanStatus::BudgetExhausted);
        }
        seen.extend(page.nodes.iter().map(|n| n.ordinal));
        after = page.page_info.continuation;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(seen, (20..40).step_by(2).collect::<Vec<_>>());
    for (sql, rows) in capture.0.lock().unwrap().iter() {
        if !sql.contains("COUNT") {
            assert!(sql.contains("LIMIT") || sql.contains("FETCH NEXT"), "{sql}");
            assert!(*rows <= 4);
        }
    }

    // Verify scan cursor principal/tenant/filter binding, TTL, key rotation, and error parity
    // on both PostgreSQL and SQL Server.
    let assert_cursor_invalid = |error: async_graphql::Error, label: &str| {
        assert_eq!(error.message, "invalid cursor", "{label}");
        let extensions = error
            .extensions
            .as_ref()
            .expect("cursor invalid must include extensions");
        assert_eq!(
            serde_json::to_value(extensions).unwrap(),
            serde_json::json!({ "code": "CURSOR_INVALID" }),
            "{label}"
        );
    };

    let mut auth_a_t1 = DbAuthContext::from_parts(
        "alice",
        vec!["reader".into()],
        vec!["records.page".into()],
        Some("tenant-1".into()),
    );
    auth_a_t1.policy_version = Some("pv-1".into());
    let mut auth_b_t1 = auth_a_t1.clone();
    auth_b_t1.user_id = Some("bob".into());
    auth_b_t1.subject = Some("bob".into());
    let mut auth_a_t2 = auth_a_t1.clone();
    auth_a_t2.tenant_id = Some("tenant-2".into());
    let mut auth_a_role = auth_a_t1.clone();
    auth_a_role.roles = vec!["admin".into()];
    let mut auth_a_pv = auth_a_t1.clone();
    auth_a_pv.policy_version = Some("pv-2".into());

    let host_binding_a = AuthorizedPageBinding::builder()
        .component("workspace", "ws-1")
        .build()
        .unwrap();
    let host_binding_b = AuthorizedPageBinding::builder()
        .component("workspace", "ws-2")
        .build()
        .unwrap();

    let k1_db = db
        .clone()
        .with_authorized_scan_config(
            AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k1", [1; 32]).unwrap(), 4, 7)
                .unwrap(),
        )
        .with_scan_cursor_binding(host_binding_a.clone());
    let first_auth_page = EntityQuery::<ParityItem, Backend>::new()
        .fetch_authorized_scan(
            &k1_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let k1_cursor = first_auth_page.page_info.continuation.unwrap();
    assert!(k1_cursor.starts_with("goms2.k1."));

    // Different principal, tenant, roles, policy_version, host binding, missing auth, different
    // filter, and tampered cursor are all refused with identical CURSOR_INVALID error shape and
    // no database query.
    capture.0.lock().unwrap().clear();
    for (label, candidate_db, other_auth) in [
        ("wrong principal", k1_db.clone(), Some(&auth_b_t1)),
        ("wrong tenant", k1_db.clone(), Some(&auth_a_t2)),
        ("wrong roles", k1_db.clone(), Some(&auth_a_role)),
        ("wrong policy_version", k1_db.clone(), Some(&auth_a_pv)),
        (
            "wrong host binding",
            k1_db.clone().with_scan_cursor_binding(host_binding_b),
            Some(&auth_a_t1),
        ),
        ("missing auth", k1_db.clone(), None),
    ] {
        let err = EntityQuery::<ParityItem, Backend>::new()
            .fetch_authorized_scan(
                &candidate_db,
                None,
                other_auth,
                AuthorizedScanInput {
                    after: Some(k1_cursor.clone()),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_cursor_invalid(err, label);
    }
    let filtered_err = EntityQuery::<ParityItem, Backend>::new()
        .filter_with_entity_matching(&ParityItemWhereInput {
            ordinal: Some(IntFilter {
                gte: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_authorized_scan(
            &k1_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                after: Some(k1_cursor.clone()),
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_cursor_invalid(filtered_err, "wrong filter");
    let tampered_err = EntityQuery::<ParityItem, Backend>::new()
        .fetch_authorized_scan(
            &k1_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                after: Some(format!("{k1_cursor}AA")),
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_cursor_invalid(tampered_err, "tampered");
    assert!(
        capture.0.lock().unwrap().is_empty(),
        "refused scan cursors must not execute SQL"
    );

    // Key rotation: k2 active + accepting k1 opens k1_cursor and emits goms2.k2.; removing k1 refuses it.
    let rotating_db = db
        .clone()
        .with_authorized_scan_config(
            AuthorizedScanConfig::with_keys(
                AuthorizedPageKeys::new("k2", [2; 32])
                    .unwrap()
                    .accepting("k1", [1; 32])
                    .unwrap(),
                4,
                7,
            )
            .unwrap(),
        )
        .with_scan_cursor_binding(host_binding_a.clone());
    let rotated = EntityQuery::<ParityItem, Backend>::new()
        .fetch_authorized_scan(
            &rotating_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                after: Some(k1_cursor.clone()),
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let k2_cursor = rotated.page_info.continuation.unwrap();
    assert!(k2_cursor.starts_with("goms2.k2."));

    let k2_only_db = db
        .clone()
        .with_authorized_scan_config(
            AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k2", [2; 32]).unwrap(), 4, 7)
                .unwrap(),
        )
        .with_scan_cursor_binding(host_binding_a);
    let removed_key_err = EntityQuery::<ParityItem, Backend>::new()
        .fetch_authorized_scan(
            &k2_only_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                after: Some(k1_cursor),
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_cursor_invalid(removed_key_err, "removed key");

    // Short TTL expires and returns identical CURSOR_INVALID error.
    let short_ttl_db = db.clone().with_authorized_scan_config(
        AuthorizedScanConfig::new([9; 32], 4, 7)
            .with_cursor_ttl(std::time::Duration::from_millis(60))
            .unwrap(),
    );
    let expiring = EntityQuery::<ParityItem, Backend>::new()
        .fetch_authorized_scan(
            &short_ttl_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .page_info
        .continuation
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(90)).await;
    let expired_err = EntityQuery::<ParityItem, Backend>::new()
        .fetch_authorized_scan(
            &short_ttl_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                after: Some(expiring),
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_cursor_invalid(expired_err, "expired");
}

pub fn seed_sql() -> String {
    let text = if cfg!(feature = "_mssql") {
        "NVARCHAR"
    } else {
        "VARCHAR"
    };
    let mut sql = format!(
        "CREATE TABLE pagination_parity (id {text}(40) PRIMARY KEY, ordinal BIGINT NOT NULL, bucket INTEGER, owner {text}(10) NOT NULL);"
    );
    for i in 0..40 {
        sql.push_str(&format!(
            "INSERT INTO pagination_parity VALUES ('{i:04}', {i}, {}, '{}');",
            if i < 30 { "1" } else { "NULL" },
            if i % 2 == 0 { "a" } else { "b" }
        ));
    }
    sql.push_str(&format!(
        "CREATE TABLE pagination_grants (id {text}(40) PRIMARY KEY, owner {text}(10), subject {text}(40)); INSERT INTO pagination_grants VALUES ('grant', 'a', 'reader');"
    ));
    sql
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "pagination_grants",
        plural = "PaginationGrants",
        schema_policy = "external_read_only"
    )
)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(
        backend = "postgres",
        table = "pagination_grants",
        plural = "PaginationGrants",
        schema_policy = "external_read_only"
    )
)]
struct ParityGrant {
    #[primary_key]
    id: String,
    owner: String,
    #[filterable(type = "string")]
    #[sortable]
    subject: String,
}
