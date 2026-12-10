#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
#![allow(dead_code)]

use async_graphql::{Request, SimpleObject, Variables};
use graphql_orm::db::Database;
use graphql_orm::graphql::auth::AuthSubject;
use graphql_orm::graphql::orm::{
    ApplyOptions, ColumnBackupPolicy, DatabaseBackend, Entity, EntityMetadata, FieldPolicy,
    GeneratedRelationReadability, GraphqlOrmBackupRuntime, MigrationRisk, MigrationStep,
    MutationEvent, MutationHook, MutationLimit, MutationPhase, OrderDirection, RestoreContext,
    RuntimeSchema, RuntimeSchemaDiagnosticCode, SchemaModel, SchemaPolicy, SortKeyRebuildOptions,
    SqlValue, WriteInputTransform, build_migration_plan,
};
use graphql_orm::graphql::pagination::{KeysetConnectionInput, KeysetPageInput};
use graphql_orm::prelude::*;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqlitePoolOptions;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

async fn sqlite_db(policy: SchemaPolicy) -> Database<SqliteBackend> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connect sqlite memory pool");
    Database::builder(pool).schema_policy(policy).build()
}

async fn apply_entities(
    db: &Database<SqliteBackend>,
    version: &str,
    entities: &[&'static EntityMetadata],
    options: ApplyOptions,
) {
    let plan = db
        .schema()
        .plan_migration_to_entities(version, "test migration", entities)
        .await
        .expect("plan migration");
    db.schema()
        .apply_migration(&plan, options)
        .await
        .expect("apply migration");
}

// ---------------------------------------------------------------------------
// 1. Ordering, relations, keyset pagination, and write paths
// ---------------------------------------------------------------------------

mod ordering_and_writes {
    use super::*;

    #[derive(
        SimpleObject,
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        Clone,
        Debug,
        PartialEq,
        Serialize,
        Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        table = "sort_sites",
        plural = "SortSites",
        backend = "sqlite",
        policy = "open"
    )]
    pub struct SortSite {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        pub name: String,
        #[graphql(skip)]
        #[relation(
            target = "SortDevice",
            from = "id",
            to = "site_id",
            multiple,
            nested_create
        )]
        pub devices: Vec<SortDevice>,
    }

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "sort_devices",
        plural = "SortDevices",
        backend = "sqlite",
        upsert = "hostname",
        keyset = "ip_address asc, id asc",
        nested_create_keys = ["site_id"],
        policy = "open"
    )]
    pub struct SortDevice {
        #[primary_key]
        #[sortable]
        #[filterable]
        pub id: String,
        #[filterable]
        pub site_id: String,
        #[unique]
        #[filterable]
        #[sortable]
        pub hostname: String,
        #[filterable]
        #[sortable]
        #[graphql_orm(sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer)]
        pub ip_address: Option<String>,
    }

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "tenant_sort_devices",
        plural = "TenantSortDevices",
        backend = "sqlite",
        repository_mutations = true,
        upsert = "tenant_id, code",
        policy = "open"
    )]
    pub struct TenantSortDevice {
        #[primary_key]
        #[sortable]
        #[filterable]
        #[graphql_orm(auto_generated = false)]
        pub tenant_id: String,
        #[primary_key]
        #[sortable]
        #[filterable]
        #[graphql_orm(auto_generated = false)]
        pub code: String,
        #[sortable]
        #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
        pub ip_address: String,
    }

    schema_roots! {
        auth: "none",
        client_metadata: true,
        entities: [SortSite, SortDevice],
    }

    #[tokio::test]
    async fn sqlite_ordering_relations_and_keyset_pagination_with_ties_and_nulls() {
        let db = sqlite_db(SchemaPolicy::Managed).await;
        apply_entities(
            &db,
            "v1_ordering",
            &[SortSite::metadata(), SortDevice::metadata()],
            ApplyOptions::default(),
        )
        .await;

        let site = SortSite::insert(
            &db,
            CreateSortSiteInput {
                name: "dc-1".to_string(),
            },
        )
        .await
        .expect("insert site");

        // Repro dataset with IPv4 numeric pitfalls, 3 textually distinct equal-key IPv6
        // addresses, IPv4-mapped IPv6, unparseable fallbacks, and NULLs.
        let seed: Vec<(&str, Option<&str>)> = vec![
            ("host-104", Some("192.0.2.104")),
            ("host-null-b", None),
            ("host-garbage", Some("not-an-ip")),
            ("host-v6-upper", Some("2001:DB8::1")),
            ("host-2", Some("192.0.2.2")),
            ("host-v4mapped", Some("::ffff:192.0.2.1")),
            ("host-100", Some("192.0.2.100")),
            ("host-v6-expanded", Some("2001:0db8::0001")),
            ("host-empty", Some("")),
            ("host-1", Some("192.0.2.1")),
            ("host-null-a", None),
            ("host-v6-compressed", Some("2001:db8::1")),
            ("host-10", Some("10.0.0.1")),
        ];
        let mut inserted = Vec::new();
        for (hostname, ip) in &seed {
            let dev = SortDevice::insert(
                &db,
                CreateSortDeviceInput {
                    site_id: site.id.clone(),
                    hostname: (*hostname).to_string(),
                    ip_address: ip.map(str::to_string),
                },
            )
            .await
            .expect("insert device");
            inserted.push(dev);
        }

        // Verify I1 holds across all seeded rows.
        let verify = db.verify_sort_keys::<SortDevice>().await.expect("verify");
        assert_eq!(verify.scanned, seed.len() as u64);
        assert_eq!(verify.mismatched, 0);

        // Expected canonical order: (Option<Vec<u8>> with NULLS LAST, id ASC).
        let mut expected_asc = inserted.clone();
        expected_asc.sort_by(|a, b| {
            let ka = a.ip_address.as_deref().map(IpAddrSortNormalizer::sort_key);
            let kb = b.ip_address.as_deref().map(IpAddrSortNormalizer::sort_key);
            match (ka, kb) {
                (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.id.cmp(&b.id)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.id.cmp(&b.id),
            }
        });
        let expected_asc_ids: Vec<String> = expected_asc.iter().map(|d| d.id.clone()).collect();

        // Confirm the issue repro order among valid IPv4 addresses specifically.
        let ipv4_hosts: Vec<&str> = expected_asc
            .iter()
            .filter(|d| d.hostname.starts_with("host-1") || d.hostname == "host-2")
            .map(|d| d.hostname.as_str())
            .collect();
        assert_eq!(
            ipv4_hosts,
            vec!["host-10", "host-1", "host-2", "host-100", "host-104"]
        );

        // 1) Repository `order_by_fields` ASC/DESC (non-nulls in canonical order).
        let repo_asc = SortDevice::query(db.pool())
            .order_by_fields([
                (SortDeviceOrderField::IpAddress, OrderDirection::Asc),
                (SortDeviceOrderField::Id, OrderDirection::Asc),
            ])
            .fetch_all()
            .await
            .expect("repo order_by_fields asc");
        let repo_asc_non_null: Vec<&str> = repo_asc
            .iter()
            .filter(|d| d.ip_address.is_some())
            .map(|d| d.id.as_str())
            .collect();
        let expected_non_null: Vec<&str> = expected_asc
            .iter()
            .filter(|d| d.ip_address.is_some())
            .map(|d| d.id.as_str())
            .collect();
        assert_eq!(repo_asc_non_null, expected_non_null);

        let repo_desc = SortDevice::query(db.pool())
            .order_by_fields([
                (SortDeviceOrderField::IpAddress, OrderDirection::Desc),
                (SortDeviceOrderField::Id, OrderDirection::Desc),
            ])
            .fetch_all()
            .await
            .expect("repo order_by_fields desc");
        let repo_desc_non_null: Vec<&str> = repo_desc
            .iter()
            .filter(|d| d.ip_address.is_some())
            .map(|d| d.id.as_str())
            .collect();
        let mut expected_desc_non_null = expected_non_null.clone();
        expected_desc_non_null.reverse();
        assert_eq!(repo_desc_non_null, expected_desc_non_null);

        // 2) GraphQL `orderBy` ASC/DESC + relation loader ordering.
        // Note: one OrderByInput sorts in field declaration order, so set only
        // `ipAddress` (the canonical key) and verify non-decreasing sort keys
        // (ties in equal-key IPv6 rows are unordered without a second term).
        let schema = schema_builder(db.clone()).finish();
        let gql_res = schema
            .execute(
                r#"
                query {
                    sortDevices(orderBy: { ipAddress: ASC }) {
                        edges {
                            node {
                                id
                                ipAddress
                            }
                        }
                    }
                    sortSites {
                        edges {
                            node {
                                devices(orderBy: { ipAddress: ASC }) {
                                    edges {
                                        node {
                                            id
                                            ipAddress
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                "#,
            )
            .await;
        assert!(
            gql_res.errors.is_empty(),
            "gql errors: {:?}",
            gql_res.errors
        );
        let data = gql_res.data.into_json().expect("json");
        let root_keys: Vec<Vec<u8>> = data["sortDevices"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|edge| edge["node"]["ipAddress"].as_str())
            .map(IpAddrSortNormalizer::sort_key)
            .collect();
        let rel_keys: Vec<Vec<u8>> = data["sortSites"]["edges"][0]["node"]["devices"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|edge| edge["node"]["ipAddress"].as_str())
            .map(IpAddrSortNormalizer::sort_key)
            .collect();
        let expected_keys: Vec<Vec<u8>> = expected_asc
            .iter()
            .filter_map(|d| d.ip_address.as_deref())
            .map(IpAddrSortNormalizer::sort_key)
            .collect();
        assert_eq!(root_keys, expected_keys);
        assert_eq!(rel_keys, expected_keys);

        let gql_desc_res = schema
            .execute(
                r#"
                query {
                    sortDevices(orderBy: { ipAddress: DESC }) {
                        edges {
                            node {
                                ipAddress
                            }
                        }
                    }
                }
                "#,
            )
            .await;
        assert!(
            gql_desc_res.errors.is_empty(),
            "gql desc errors: {:?}",
            gql_desc_res.errors
        );
        let desc_keys: Vec<Vec<u8>> =
            gql_desc_res.data.into_json().unwrap()["sortDevices"]["edges"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|edge| edge["node"]["ipAddress"].as_str())
                .map(IpAddrSortNormalizer::sort_key)
                .collect();
        let mut expected_desc_keys = expected_keys.clone();
        expected_desc_keys.reverse();
        assert_eq!(desc_keys, expected_desc_keys);

        // 3) Configured keyset (`ip_address asc, id asc`): forward and backward at page sizes 1..=n.
        let n = expected_asc_ids.len();
        for page_size in 1..=n {
            let mut collected = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let conn = SortDevice::keyset_page(
                    &db,
                    SortDeviceWhereInput::default(),
                    KeysetPageInput {
                        limit: Some(page_size as i64),
                        after: after.clone(),
                        include_total_count: false,
                    },
                )
                .await
                .expect("configured keyset forward");
                collected.extend(conn.edges.iter().map(|e| e.node.id.clone()));
                if !conn.page_info.has_next_page {
                    break;
                }
                after = conn.page_info.end_cursor.clone();
                assert!(after.is_some());
            }
            assert_eq!(
                collected, expected_asc_ids,
                "configured keyset forward mismatch at page_size={page_size}"
            );

            let mut back_pages: Vec<Vec<String>> = Vec::new();
            let mut before: Option<String> = None;
            loop {
                let conn = SortDevice::keyset_connection_page(
                    &db,
                    SortDeviceWhereInput::default(),
                    KeysetConnectionInput {
                        first: None,
                        after: None,
                        last: Some(page_size as i64),
                        before: before.clone(),
                        include_total_count: false,
                    },
                )
                .await
                .expect("configured keyset backward");
                back_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
                if !conn.page_info.has_previous_page {
                    break;
                }
                before = conn.page_info.start_cursor.clone();
                assert!(before.is_some());
            }
            back_pages.reverse();
            let backward_collected: Vec<String> = back_pages.into_iter().flatten().collect();
            assert_eq!(
                backward_collected, expected_asc_ids,
                "configured keyset backward mismatch at page_size={page_size}"
            );
        }

        // 4) Runtime keyset (`KeysetOrderByInput`) for BOTH ASC and DESC at page sizes 1..=n.
        let mut expected_desc = inserted.clone();
        expected_desc.sort_by(|a, b| {
            let ka = a.ip_address.as_deref().map(IpAddrSortNormalizer::sort_key);
            let kb = b.ip_address.as_deref().map(IpAddrSortNormalizer::sort_key);
            match (ka, kb) {
                (Some(x), Some(y)) => y.cmp(&x).then_with(|| a.id.cmp(&b.id)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.id.cmp(&b.id),
            }
        });
        let expected_desc_ids: Vec<String> = expected_desc.iter().map(|d| d.id.clone()).collect();

        for (dir, expected_ids) in [
            (OrderDirection::Asc, &expected_asc_ids),
            (OrderDirection::Desc, &expected_desc_ids),
        ] {
            let order =
                SortDeviceKeysetOrderByInput::ordered([(SortDeviceOrderField::IpAddress, dir)])
                    .expect("build runtime keyset order");
            for page_size in 1..=n {
                let mut collected = Vec::new();
                let mut after = None;
                loop {
                    let conn = SortDevice::keyset_connection_page_ordered(
                        &db,
                        SortDeviceWhereInput::default(),
                        Some(order.clone()),
                        KeysetConnectionInput {
                            first: Some(page_size as i64),
                            after,
                            last: None,
                            before: None,
                            include_total_count: false,
                        },
                    )
                    .await
                    .expect("runtime keyset forward");
                    collected.extend(conn.edges.iter().map(|e| e.node.id.clone()));
                    if !conn.page_info.has_next_page {
                        break;
                    }
                    after = conn.page_info.end_cursor;
                }
                assert_eq!(
                    &collected, expected_ids,
                    "runtime keyset forward {dir:?} mismatch at page_size={page_size}"
                );

                let mut back_pages: Vec<Vec<String>> = Vec::new();
                let mut before = None;
                loop {
                    let conn = SortDevice::keyset_connection_page_ordered(
                        &db,
                        SortDeviceWhereInput::default(),
                        Some(order.clone()),
                        KeysetConnectionInput {
                            first: None,
                            after: None,
                            last: Some(page_size as i64),
                            before,
                            include_total_count: false,
                        },
                    )
                    .await
                    .expect("runtime keyset backward");
                    back_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
                    if !conn.page_info.has_previous_page {
                        break;
                    }
                    before = conn.page_info.start_cursor;
                }
                back_pages.reverse();
                let backward_collected: Vec<String> = back_pages.into_iter().flatten().collect();
                assert_eq!(
                    &backward_collected, expected_ids,
                    "runtime keyset backward {dir:?} mismatch at page_size={page_size}"
                );
            }
        }
    }

    struct IpRewriteTransform;

    impl WriteInputTransform<SqliteBackend> for IpRewriteTransform {
        fn before_create<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database<SqliteBackend>,
            entity_name: &'static str,
            input: &'a mut (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if entity_name == "SortDevice" {
                    let input = input
                        .downcast_mut::<CreateSortDeviceInput>()
                        .expect("CreateSortDeviceInput");
                    if input.ip_address.as_deref() == Some("transform-me") {
                        input.ip_address = Some("198.51.100.42".to_string());
                    }
                }
                Ok(())
            })
        }

        fn before_update<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database<SqliteBackend>,
            entity_name: &'static str,
            _existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
            input: &'a mut (dyn std::any::Any + Send + Sync),
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if entity_name == "SortDevice" {
                    let input = input
                        .downcast_mut::<UpdateSortDeviceInput>()
                        .expect("UpdateSortDeviceInput");
                    if input.ip_address == Some(Some("transform-update".to_string())) {
                        input.ip_address = Some(Some("203.0.113.7".to_string()));
                    }
                }
                Ok(())
            })
        }
    }

    struct AllowAllEntityPolicy;

    impl graphql_orm::graphql::orm::EntityPolicy<SqliteBackend> for AllowAllEntityPolicy {
        fn can_access_entity<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database<SqliteBackend>,
            _entity_name: &'static str,
            _policy_key: Option<&'static str>,
            _access: graphql_orm::graphql::orm::EntityAccessKind,
            _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    #[tokio::test]
    async fn every_write_path_preserves_invariant_i1_and_runs_after_input_transform() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("sqlite pool");
        let mut db = Database::builder(pool.clone())
            .schema_policy(SchemaPolicy::Managed)
            .build();
        db.set_write_input_transform(IpRewriteTransform);
        db.set_entity_policy(AllowAllEntityPolicy);
        apply_entities(
            &db,
            "v1_writes",
            &[
                SortSite::metadata(),
                SortDevice::metadata(),
                TenantSortDevice::metadata(),
            ],
            ApplyOptions::default(),
        )
        .await;

        let assert_clean =
            |label: &'static str, report: graphql_orm::graphql::orm::SortKeyRebuildReport| {
                assert_eq!(
                    report.mismatched, 0,
                    "I1 violated after {label}: {report:?}"
                );
            };

        let schema = schema_builder(db.clone()).finish();

        // 1. Nested GraphQL create (parent + child).
        let nested = schema
            .execute(
                r#"
                mutation {
                    createSortSite(input: {
                        name: "nested-site",
                        devices: [
                            { hostname: "nested-1", ipAddress: "192.0.2.50" },
                            { hostname: "nested-null", ipAddress: null }
                        ]
                    }) {
                        success
                        sortSite { id }
                    }
                }
                "#,
            )
            .await;
        assert!(nested.errors.is_empty(), "{:?}", nested.errors);
        let site_id = nested.data.into_json().unwrap()["createSortSite"]["sortSite"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_clean(
            "nested_create",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        // 2. Single GraphQL create + WriteInputTransform post-transform key check.
        let created = schema
            .execute(
                Request::new(
                    r#"
                    mutation($siteId: String!) {
                        createSortDevice(input: {
                            siteId: $siteId,
                            hostname: "gql-create",
                            ipAddress: "transform-me"
                        }) {
                            success
                            sortDevice { id ipAddress }
                        }
                    }
                    "#,
                )
                .variables(Variables::from_json(
                    serde_json::json!({ "siteId": site_id }),
                )),
            )
            .await;
        assert!(created.errors.is_empty(), "{:?}", created.errors);
        let created_json = created.data.into_json().unwrap();
        let dev_id = created_json["createSortDevice"]["sortDevice"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            created_json["createSortDevice"]["sortDevice"]["ipAddress"],
            "198.51.100.42"
        );
        assert_clean(
            "graphql_create_with_transform",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        // 3. Repository insert & insert_many.
        let repo_dev = SortDevice::insert(
            &db,
            CreateSortDeviceInput {
                site_id: site_id.clone(),
                hostname: "repo-insert".to_string(),
                ip_address: Some("10.1.2.3".to_string()),
            },
        )
        .await
        .expect("repo insert");
        assert_clean(
            "repo_insert",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        SortDevice::insert_many(
            &db,
            vec![
                CreateSortDeviceInput {
                    site_id: site_id.clone(),
                    hostname: "repo-many-1".to_string(),
                    ip_address: Some("2001:db8::9".to_string()),
                },
                CreateSortDeviceInput {
                    site_id: site_id.clone(),
                    hostname: "repo-many-2".to_string(),
                    ip_address: None,
                },
            ],
        )
        .await
        .expect("repo insert_many");
        assert_clean(
            "repo_insert_many",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        // 4. GraphQL upsert: insert branch then conflict update branch.
        for ip in ["192.0.2.10", "2001:db8::abcd"] {
            let res = schema
                .execute(
                    Request::new(
                        r#"
                        mutation($siteId: String!, $ip: String!) {
                            upsertSortDevice(input: {
                                siteId: $siteId,
                                hostname: "gql-upsert",
                                ipAddress: $ip
                            }) {
                                success
                                sortDevice { ipAddress }
                            }
                        }
                        "#,
                    )
                    .variables(Variables::from_json(serde_json::json!({
                        "siteId": site_id,
                        "ip": ip
                    }))),
                )
                .await;
            assert!(res.errors.is_empty(), "{:?}", res.errors);
            assert_clean(
                "graphql_upsert",
                db.verify_sort_keys::<SortDevice>().await.unwrap(),
            );
        }

        // 5. Repository upsert: insert branch then conflict update branch.
        for ip in [Some("192.0.2.20".to_string()), None] {
            SortDevice::upsert(
                &db,
                CreateSortDeviceInput {
                    site_id: site_id.clone(),
                    hostname: "repo-upsert".to_string(),
                    ip_address: ip,
                },
            )
            .await
            .expect("repo upsert");
            assert_clean(
                "repo_upsert",
                db.verify_sort_keys::<SortDevice>().await.unwrap(),
            );
        }

        // 6. Single update: absent field leaves shadow untouched, unchanged value self-heals,
        //    new value (via transform) updates shadow, explicit None clears shadow to NULL.
        sqlx::query("UPDATE sort_devices SET ip_address__sort = X'DEADBEEF' WHERE id = ?")
            .bind(&dev_id)
            .execute(&pool)
            .await
            .expect("corrupt shadow");
        assert_eq!(
            db.verify_sort_keys::<SortDevice>()
                .await
                .unwrap()
                .mismatched,
            1
        );
        SortDevice::update_by_id(
            &db,
            &dev_id,
            UpdateSortDeviceInput {
                hostname: Some("gql-create-renamed".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("update without ip_address");
        assert_eq!(
            db.verify_sort_keys::<SortDevice>()
                .await
                .unwrap()
                .mismatched,
            1,
            "omitted field must touch neither source nor shadow"
        );
        SortDevice::update_by_id(
            &db,
            &dev_id,
            UpdateSortDeviceInput {
                ip_address: Some(Some("198.51.100.42".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("update unchanged value");
        assert_clean(
            "update_unchanged_self_heal",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );
        SortDevice::update_by_id(
            &db,
            &dev_id,
            UpdateSortDeviceInput {
                ip_address: Some(Some("transform-update".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("update with transform");
        assert_clean(
            "update_with_transform",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );
        SortDevice::update_by_id(
            &db,
            &dev_id,
            UpdateSortDeviceInput {
                ip_address: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("update to null");
        assert_clean(
            "update_to_null",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        // 7. Bulk update (repository `update_where` + GraphQL `updateManySortDevices`).
        SortDevice::update_where(
            &db,
            SortDeviceWhereInput {
                id: Some(StringFilter {
                    eq: Some(repo_dev.id.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateSortDeviceInput {
                ip_address: Some(Some("192.0.2.77".to_string())),
                ..Default::default()
            },
        )
        .await
        .expect("repo bulk update_where");
        assert_clean(
            "repo_bulk_update",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        let bulk_res = schema
            .execute(
                Request::new(
                    r#"
                    mutation($id: String!) {
                        updateSortDevices(
                            where: { id: { eq: $id } },
                            input: { ipAddress: "192.0.2.88" }
                        ) {
                            success
                            affectedCount
                        }
                    }
                    "#,
                )
                .variables(Variables::from_json(
                    serde_json::json!({ "id": repo_dev.id }),
                )),
            )
            .await;
        assert!(bulk_res.errors.is_empty(), "{:?}", bulk_res.errors);
        assert_clean(
            "graphql_bulk_update",
            db.verify_sort_keys::<SortDevice>().await.unwrap(),
        );

        // 8. Composite-key entity: insert, insert_if_absent, upsert (insert + update),
        //    update_by_key, update_where_bounded.
        TenantSortDevice::insert(
            &db,
            CreateTenantSortDeviceInput {
                tenant_id: "t1".to_string(),
                code: "a".to_string(),
                ip_address: "192.0.2.1".to_string(),
            },
        )
        .await
        .expect("composite insert");
        assert_clean(
            "composite_insert",
            db.verify_sort_keys::<TenantSortDevice>().await.unwrap(),
        );

        TenantSortDevice::insert_if_absent(
            &db,
            CreateTenantSortDeviceInput {
                tenant_id: "t1".to_string(),
                code: "b".to_string(),
                ip_address: "192.0.2.2".to_string(),
            },
        )
        .await
        .expect("composite insert_if_absent");
        assert_clean(
            "composite_insert_if_absent",
            db.verify_sort_keys::<TenantSortDevice>().await.unwrap(),
        );

        for ip in ["192.0.2.3", "2001:db8::3"] {
            TenantSortDevice::upsert(
                &db,
                CreateTenantSortDeviceInput {
                    tenant_id: "t1".to_string(),
                    code: "c".to_string(),
                    ip_address: ip.to_string(),
                },
            )
            .await
            .expect("composite upsert");
            assert_clean(
                "composite_upsert",
                db.verify_sort_keys::<TenantSortDevice>().await.unwrap(),
            );
        }

        TenantSortDevice::update_by_key(
            &db,
            &TenantSortDeviceKey {
                tenant_id: "t1".to_string(),
                code: "a".to_string(),
            },
            UpdateTenantSortDeviceInput {
                ip_address: Some("10.0.0.9".to_string()),
            },
        )
        .await
        .expect("composite update_by_key");
        assert_clean(
            "composite_update_by_key",
            db.verify_sort_keys::<TenantSortDevice>().await.unwrap(),
        );

        TenantSortDevice::update_where_bounded(
            &db,
            TenantSortDeviceWhereInput {
                tenant_id: Some(StringFilter {
                    eq: Some("t1".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateTenantSortDeviceInput {
                ip_address: Some("192.0.2.99".to_string()),
            },
            MutationLimit::new(10).unwrap(),
        )
        .await
        .expect("composite update_where_bounded");
        assert_clean(
            "composite_update_where_bounded",
            db.verify_sort_keys::<TenantSortDevice>().await.unwrap(),
        );
    }
}

// ---------------------------------------------------------------------------
// 2. Migration, rebuild_sort_keys, verify_sort_keys, ExternalReadOnly/Writable
// ---------------------------------------------------------------------------

mod migration_and_rebuild {
    use super::*;

    mod before {
        use super::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize,
        )]
        #[graphql_entity(
            table = "mig_devices",
            plural = "MigDevices",
            backend = "sqlite",
            policy = "open"
        )]
        pub struct LegacyDevice {
            #[primary_key]
            #[sortable]
            pub id: String,
            #[sortable]
            pub ip_address: Option<String>,
        }
    }

    mod after {
        use super::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize,
        )]
        #[graphql_entity(
            table = "mig_devices",
            plural = "MigDevices",
            backend = "sqlite",
            policy = "open"
        )]
        pub struct OptedInDevice {
            #[primary_key]
            #[sortable]
            pub id: String,
            #[sortable]
            #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
            pub ip_address: Option<String>,
        }
    }

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "ext_ro_devices",
        plural = "ExtRoDevices",
        backend = "sqlite",
        schema_policy = "external_read_only",
        policy = "open"
    )]
    pub struct ExternalRoDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        #[graphql_orm(
            sort_normalizer = IpAddrSortNormalizer,
            sort_column = "custom_ip_sort"
        )]
        pub ip_address: Option<String>,
    }

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "ext_rw_devices",
        plural = "ExtRwDevices",
        backend = "sqlite",
        schema_policy = "external_writable",
        policy = "open"
    )]
    pub struct ExternalRwDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        #[graphql_orm(
            sort_normalizer = IpAddrSortNormalizer,
            sort_column = "custom_ip_sort"
        )]
        pub ip_address: Option<String>,
    }

    #[tokio::test]
    async fn migration_adds_shadow_and_index_then_verify_and_rebuild_converge() {
        let db = sqlite_db(SchemaPolicy::Managed).await;

        apply_entities(
            &db,
            "v1_legacy",
            &[before::LegacyDevice::metadata()],
            ApplyOptions::default(),
        )
        .await;
        for ip in [
            Some("192.0.2.104"),
            Some("192.0.2.2"),
            Some("192.0.2.100"),
            Some("192.0.2.1"),
            Some("2001:db8::1"),
            Some("garbage"),
            None,
        ] {
            before::LegacyDevice::insert(
                &db,
                before::CreateLegacyDeviceInput {
                    ip_address: ip.map(str::to_string),
                },
            )
            .await
            .expect("insert legacy row");
        }

        // Plan upgrade to opted-in entity: must be AddColumn + CreateIndex, both Additive.
        let planned = db
            .schema()
            .plan_migration_to_entities(
                "v2_sort_key",
                "add canonical IP sort key",
                &[after::OptedInDevice::metadata()],
            )
            .await
            .expect("plan upgrade");
        assert!(
            planned.steps.iter().any(|planned_step| matches!(
                &planned_step.step,
                MigrationStep::AddColumn { table_name, column }
                if table_name == "mig_devices" && column.name == "ip_address__sort" && column.nullable
            )),
            "expected AddColumn for nullable ip_address__sort: {:?}",
            planned.steps
        );
        assert!(
            planned.steps.iter().any(|planned_step| matches!(
                &planned_step.step,
                MigrationStep::CreateIndex { table_name, index }
                if table_name == "mig_devices" && index.columns == ["ip_address__sort"]
            )),
            "expected CreateIndex for ip_address__sort: {:?}",
            planned.steps
        );
        assert!(
            planned
                .steps
                .iter()
                .all(|step| step.risk == MigrationRisk::Additive),
            "all upgrade steps must be Additive: {:?}",
            planned.steps
        );

        // Apply with additive_only = true.
        db.schema()
            .apply_migration(
                &planned,
                ApplyOptions {
                    additive_only: true,
                    ..ApplyOptions::default()
                },
            )
            .await
            .expect("apply additive upgrade");

        // Before rebuild: 7 scanned, 6 non-null rows mismatched (NULL row already matches NULL).
        let before_report = db
            .verify_sort_keys::<after::OptedInDevice>()
            .await
            .expect("verify before");
        assert_eq!(before_report.scanned, 7);
        assert_eq!(before_report.mismatched, 6);
        assert_eq!(before_report.updated, 0);

        // Rebuild in small batches of 2 to exercise multi-batch PK keyset iteration.
        let rebuilt = db
            .rebuild_sort_keys::<after::OptedInDevice>(SortKeyRebuildOptions {
                batch_size: 2,
                dry_run: false,
            })
            .await
            .expect("rebuild");
        assert_eq!(rebuilt.scanned, 7);
        assert_eq!(rebuilt.mismatched, 6);
        assert_eq!(rebuilt.updated, 6);

        // After rebuild: 0 mismatches.
        let after_report = db
            .verify_sort_keys::<after::OptedInDevice>()
            .await
            .expect("verify after");
        assert_eq!(after_report.scanned, 7);
        assert_eq!(after_report.mismatched, 0);
        assert_eq!(after_report.updated, 0);

        // Verify ordering now returns numeric order.
        let ordered = after::OptedInDevice::query(db.pool())
            .order_by_fields([(
                after::OptedInDeviceOrderField::IpAddress,
                OrderDirection::Asc,
            )])
            .fetch_all()
            .await
            .expect("query ordered");
        let non_null_ips: Vec<&str> = ordered
            .iter()
            .filter_map(|d| d.ip_address.as_deref())
            .collect();
        assert_eq!(
            non_null_ips,
            vec![
                "192.0.2.1",
                "192.0.2.2",
                "192.0.2.100",
                "192.0.2.104",
                "2001:db8::1",
                "garbage",
            ]
        );
    }

    #[tokio::test]
    async fn external_read_only_and_external_writable_contracts() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("sqlite pool");

        // Table missing `custom_ip_sort` fails validation under ExternalReadOnly.
        sqlx::query("CREATE TABLE ext_ro_devices (id TEXT PRIMARY KEY, ip_address TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        let ro_db = Database::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalReadOnly)
            .build();
        let report = ro_db
            .schema()
            .validate_against_entities(&[ExternalRoDevice::metadata()])
            .await
            .expect("validate");
        assert!(
            report.has_errors(),
            "missing shadow column under ExternalReadOnly must fail validation"
        );

        // Provision the shadow column externally; verify_sort_keys works, rebuild_sort_keys is refused.
        sqlx::query("ALTER TABLE ext_ro_devices ADD COLUMN custom_ip_sort BLOB")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO ext_ro_devices (id, ip_address, custom_ip_sort) VALUES ('1', '192.0.2.1', NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let dry = ro_db
            .verify_sort_keys::<ExternalRoDevice>()
            .await
            .expect("dry_run verify allowed under ExternalReadOnly");
        assert_eq!(dry.scanned, 1);
        assert_eq!(dry.mismatched, 1);
        assert_eq!(dry.updated, 0);

        let write_err = ro_db
            .rebuild_sort_keys::<ExternalRoDevice>(SortKeyRebuildOptions::default())
            .await
            .expect_err("rebuild_sort_keys must be refused under ExternalReadOnly");
        assert!(
            write_err
                .to_string()
                .contains("does not allow entity writes"),
            "unexpected error: {write_err}"
        );

        // ExternalWritable with custom sort_column allows writes + rebuild.
        sqlx::query(
            "CREATE TABLE ext_rw_devices (id TEXT PRIMARY KEY, ip_address TEXT, custom_ip_sort BLOB)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO ext_rw_devices (id, ip_address, custom_ip_sort) VALUES ('ext-1', '192.0.2.10', NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let rw_db = Database::builder(pool.clone())
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        let rebuilt = rw_db
            .rebuild_sort_keys::<ExternalRwDevice>(SortKeyRebuildOptions::default())
            .await
            .expect("rebuild allowed under ExternalWritable");
        assert_eq!(rebuilt.updated, 1);
        ExternalRwDevice::insert(
            &rw_db,
            CreateExternalRwDeviceInput {
                ip_address: Some("192.0.2.2".to_string()),
            },
        )
        .await
        .expect("insert under ExternalWritable");
        let after = rw_db.verify_sort_keys::<ExternalRwDevice>().await.unwrap();
        assert_eq!(after.scanned, 2);
        assert_eq!(after.mismatched, 0);
    }

    #[test]
    fn plan_only_golden_sql_for_sqlite_postgres_and_mssql() {
        let base_meta = after::OptedInDevice::metadata();

        for (backend, expected_col_sql, expected_idx_substr) in [
            (
                DatabaseBackend::Sqlite,
                "ip_address__sort BLOB",
                r#"CREATE INDEX "idx_mig_devices_ip_address__sort" ON "mig_devices" ("ip_address__sort")"#,
            ),
            (
                DatabaseBackend::Postgres,
                "ip_address__sort BYTEA",
                r#"CREATE INDEX "idx_mig_devices_ip_address__sort" ON "mig_devices" ("ip_address__sort")"#,
            ),
            (
                DatabaseBackend::Mssql,
                "ip_address__sort VARBINARY(64)",
                "CREATE INDEX [idx_mig_devices_ip_address__sort] ON [mig_devices] ([ip_address__sort])",
            ),
        ] {
            let mut fields = base_meta.fields.to_vec();
            for field in &mut fields {
                if field.name == "ip_address__sort" {
                    field.sql_type = graphql_orm::graphql::orm::__sort_key_sql_type(
                        backend,
                        IpAddrSortNormalizer::MAX_LEN,
                    );
                }
            }
            let meta = EntityMetadata {
                fields: fields.into_boxed_slice(),
                ..base_meta.clone()
            };
            let target = SchemaModel::from_entities(&[&meta]);
            let empty_live = SchemaModel::from_entities(&[]);
            let plan = build_migration_plan(backend, &empty_live, &target);
            let joined = plan.statements.join("\n");
            assert!(
                joined.contains(expected_col_sql),
                "missing `{expected_col_sql}` in {backend:?} plan:\n{joined}"
            );
            assert!(
                joined.contains(expected_idx_substr),
                "missing `{expected_idx_substr}` in {backend:?} plan:\n{joined}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Authorization, zero exposure, sensitive redaction, cursor invalidation,
//    runtime IR refusal, and backup round-trip
// ---------------------------------------------------------------------------

mod security_ir_and_backup {
    use super::*;

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "secured_devices",
        plural = "SecuredDevices",
        backend = "sqlite",
        keyset = "ip_address asc, id asc",
        policy = "open"
    )]
    pub struct SecuredDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        #[graphql_orm(
            read_policy = "device.read_ip",
            sensitive,
            sort_normalizer = IpAddrSortNormalizer
        )]
        pub ip_address: Option<String>,
    }

    schema_roots! {
        auth: "none",
        client_metadata: true,
        entities: [SecuredDevice],
    }

    struct ToggleFieldPolicy {
        allow_ip: Arc<AtomicBool>,
    }

    impl FieldPolicy<SqliteBackend> for ToggleFieldPolicy {
        fn can_read_field<'a>(
            &'a self,
            _ctx: &'a async_graphql::Context<'_>,
            _db: &'a Database<SqliteBackend>,
            _entity_name: &'static str,
            _field_name: &'static str,
            policy_key: Option<&'static str>,
            _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let allow =
                policy_key != Some("device.read_ip") || self.allow_ip.load(Ordering::SeqCst);
            Box::pin(async move { Ok(allow) })
        }

        fn can_write_field<'a>(
            &'a self,
            _ctx: &'a async_graphql::Context<'_>,
            _db: &'a Database<SqliteBackend>,
            _entity_name: &'static str,
            _field_name: &'static str,
            _policy_key: Option<&'static str>,
            _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
            _value: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }

        fn can_read_repository_field<'a>(
            &'a self,
            _ctx: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
            _db: &'a Database<SqliteBackend>,
            _entity_name: &'static str,
            _field_name: &'static str,
            policy_key: Option<&'static str>,
            _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let allow =
                policy_key != Some("device.read_ip") || self.allow_ip.load(Ordering::SeqCst);
            Box::pin(async move { Ok(allow) })
        }
    }

    struct CapturingHook {
        events: Arc<Mutex<Vec<(String, SqlValue)>>>,
    }

    impl MutationHook<SqliteBackend> for CapturingHook {
        fn on_mutation<'a>(
            &'a self,
            _gql_ctx: Option<&'a async_graphql::Context<'_>>,
            _ctx: &'a mut graphql_orm::graphql::orm::MutationContext<'_, SqliteBackend>,
            event: &'a MutationEvent,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
            if event.phase == MutationPhase::After {
                let mut guard = self.events.lock().unwrap();
                for change in &event.changes {
                    guard.push((change.field.clone(), change.value.clone()));
                }
            }
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn read_policy_enforcement_zero_exposure_and_sensitive_redaction() {
        let allow_ip = Arc::new(AtomicBool::new(false));
        let captured = Arc::new(Mutex::new(Vec::new()));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let mut db = Database::builder(pool)
            .schema_policy(SchemaPolicy::Managed)
            .build();
        db.set_field_policy(ToggleFieldPolicy {
            allow_ip: allow_ip.clone(),
        });
        db.set_mutation_hook(CapturingHook {
            events: captured.clone(),
        });
        apply_entities(
            &db,
            "v1_secured",
            &[SecuredDevice::metadata()],
            ApplyOptions::default(),
        )
        .await;

        SecuredDevice::insert(
            &db,
            CreateSecuredDeviceInput {
                ip_address: Some("192.0.2.100".to_string()),
            },
        )
        .await
        .unwrap();
        SecuredDevice::insert(
            &db,
            CreateSecuredDeviceInput {
                ip_address: Some("192.0.2.2".to_string()),
            },
        )
        .await
        .unwrap();

        // Sensitive propagation + m2: mutation hook sees redacted source and NEVER sees shadow.
        {
            let guard = captured.lock().unwrap();
            let ip_changes: Vec<&SqlValue> = guard
                .iter()
                .filter(|(f, _)| f == "ip_address")
                .map(|(_, v)| v)
                .collect();
            let shadow_changes: Vec<&SqlValue> = guard
                .iter()
                .filter(|(f, _)| f == "ip_address__sort")
                .map(|(_, v)| v)
                .collect();
            assert!(!ip_changes.is_empty());
            assert!(
                shadow_changes.is_empty(),
                "internal shadow column leaked into sensitive MutationHook changes: {shadow_changes:?}"
            );
            assert!(
                ip_changes
                    .iter()
                    .all(|v| **v == SqlValue::String("[redacted]".to_string())),
                "source not redacted: {ip_changes:?}"
            );
        }

        // Zero exposure checks: column_names, SDL, semantic metadata, client metadata,
        // GeneratedRelationReadability::COLUMNS.
        assert!(!SecuredDevice::column_names().contains(&"ip_address__sort"));
        assert!(
            <SecuredDevice as GeneratedRelationReadability>::COLUMNS
                .contains(&("ip_address__sort", false))
        );
        let schema = schema_builder(db.clone()).finish();
        let sdl = schema.sdl();
        assert!(
            !sdl.contains("ip_address__sort") && !sdl.contains("ipAddressSort"),
            "shadow column leaked into SDL:\n{sdl}"
        );
        let semantic = SecuredDevice::graphql_semantic_metadata().unwrap();
        assert!(
            semantic
                .fields
                .iter()
                .all(|f| !f.field_name.contains("sort") && !f.field_name.contains("__sort"))
        );
        let client_meta = graphql_orm_client_metadata();
        let client_json = serde_json::to_string(&client_meta).unwrap();
        assert!(
            !client_json.contains("ip_address__sort"),
            "shadow column leaked into client metadata: {client_json}"
        );

        // Subscription selecting shadow column is rejected by GraphQL validation.
        let sub_err = schema
            .execute(
                "subscription { securedDeviceChanged { securedDevice { id ip_address__sort } } }",
            )
            .await;
        assert!(!sub_err.errors.is_empty());

        // Read policy DENIED: both GraphQL and repository ordering & keyset fail.
        let gql_order_denied = schema
            .execute(
                Request::new(
                    "query { securedDevices(orderBy: { ipAddress: ASC }) { edges { node { id } } } }",
                )
                .data(AuthSubject::new("u1")),
            )
            .await;
        assert!(
            !gql_order_denied.errors.is_empty(),
            "GraphQL orderBy must deny when read_policy denies"
        );
        let gql_keyset_denied = schema
            .execute(
                Request::new(
                    "query { securedDevicesKeyset(page: { limit: 2 }) { edges { node { id } } } }",
                )
                .data(AuthSubject::new("u1")),
            )
            .await;
        assert!(
            !gql_keyset_denied.errors.is_empty(),
            "GraphQL keyset must deny when read_policy denies"
        );
        let repo_keyset_denied = SecuredDevice::keyset_connection_page_ordered(
            &db,
            SecuredDeviceWhereInput::default(),
            Some(
                SecuredDeviceKeysetOrderByInput::ordered([(
                    SecuredDeviceOrderField::IpAddress,
                    OrderDirection::Asc,
                )])
                .unwrap(),
            ),
            KeysetConnectionInput {
                first: Some(2),
                after: None,
                last: None,
                before: None,
                include_total_count: false,
            },
        )
        .await;
        assert!(
            repo_keyset_denied.is_err(),
            "repository keyset must deny when read_policy denies"
        );

        // Read policy ALLOWED: GraphQL and repository ordering & keyset succeed in numeric order.
        allow_ip.store(true, Ordering::SeqCst);
        let gql_allowed = schema
            .execute(
                Request::new(
                    "query { securedDevices(orderBy: { ipAddress: ASC }) { edges { node { ipAddress } } } }",
                )
                .data(AuthSubject::new("u1")),
            )
            .await;
        assert!(gql_allowed.errors.is_empty(), "{:?}", gql_allowed.errors);
        let ips: Vec<String> = gql_allowed.data.into_json().unwrap()["securedDevices"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["node"]["ipAddress"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ips, vec!["192.0.2.2", "192.0.2.100"]);

        let repo_allowed = SecuredDevice::keyset_connection_page_ordered(
            &db,
            SecuredDeviceWhereInput::default(),
            Some(
                SecuredDeviceKeysetOrderByInput::ordered([(
                    SecuredDeviceOrderField::IpAddress,
                    OrderDirection::Asc,
                )])
                .unwrap(),
            ),
            KeysetConnectionInput {
                first: Some(2),
                after: None,
                last: None,
                before: None,
                include_total_count: false,
            },
        )
        .await
        .expect("repository keyset allowed");
        let repo_ips: Vec<Option<String>> = repo_allowed
            .edges
            .into_iter()
            .map(|e| e.node.ip_address)
            .collect();
        assert_eq!(
            repo_ips,
            vec![
                Some("192.0.2.2".to_string()),
                Some("192.0.2.100".to_string())
            ]
        );
    }

    #[test]
    fn runtime_ir_refuses_sort_keyed_entity_with_unsupported_capability() {
        let err = RuntimeSchema::from_static_entities(&[SecuredDevice::metadata()])
            .expect_err("sort-keyed entity must be refused by runtime IR");
        assert!(
            err.diagnostics()
                .iter()
                .any(|diag| diag.code == RuntimeSchemaDiagnosticCode::UnsupportedCapability),
            "expected UnsupportedCapability diagnostic, got: {err:?}"
        );
    }

    // Cursor invalidation (pre-opt-in raw cursor -> CURSOR_INVALID on opted-in entity).
    mod raw_cursor {
        use super::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize,
        )]
        #[graphql_entity(
            table = "cursor_devices",
            plural = "CursorDevices",
            backend = "sqlite",
            keyset = "ip_address asc, id asc",
            policy = "open"
        )]
        pub struct RawCursorDevice {
            #[primary_key]
            #[sortable]
            pub id: String,
            #[sortable]
            pub ip_address: Option<String>,
        }
    }

    mod normalized_cursor {
        use super::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize,
        )]
        #[graphql_entity(
            table = "cursor_devices",
            plural = "CursorDevices",
            backend = "sqlite",
            keyset = "ip_address asc, id asc",
            policy = "open"
        )]
        pub struct NormalizedCursorDevice {
            #[primary_key]
            #[sortable]
            pub id: String,
            #[sortable]
            #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
            pub ip_address: Option<String>,
        }
    }

    #[tokio::test]
    async fn raw_column_cursor_is_rejected_with_cursor_invalid_after_opt_in() {
        let db = sqlite_db(SchemaPolicy::Managed).await;
        apply_entities(
            &db,
            "v1_cursor",
            &[normalized_cursor::NormalizedCursorDevice::metadata()],
            ApplyOptions::default(),
        )
        .await;
        normalized_cursor::NormalizedCursorDevice::insert(
            &db,
            normalized_cursor::CreateNormalizedCursorDeviceInput {
                ip_address: Some("192.0.2.1".to_string()),
            },
        )
        .await
        .unwrap();
        normalized_cursor::NormalizedCursorDevice::insert(
            &db,
            normalized_cursor::CreateNormalizedCursorDeviceInput {
                ip_address: Some("192.0.2.2".to_string()),
            },
        )
        .await
        .unwrap();

        let raw_page = raw_cursor::RawCursorDevice::keyset_page(
            &db,
            raw_cursor::RawCursorDeviceWhereInput::default(),
            KeysetPageInput {
                limit: Some(1),
                after: None,
                include_total_count: false,
            },
        )
        .await
        .expect("raw keyset page");
        let old_cursor = raw_page.page_info.end_cursor.expect("raw cursor emitted");

        let err = normalized_cursor::NormalizedCursorDevice::keyset_page(
            &db,
            normalized_cursor::NormalizedCursorDeviceWhereInput::default(),
            KeysetPageInput {
                limit: Some(1),
                after: Some(old_cursor),
                include_total_count: false,
            },
        )
        .await
        .expect_err("old cursor must be rejected");
        assert_eq!(err.code, OrmErrorCode::CursorInvalid);
    }

    // Backup round-trip: include preserves shadow keys; exclude/redact omit shadow until rebuild.
    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "backup_inc_devices",
        plural = "BackupIncDevices",
        backend = "sqlite",
        policy = "open"
    )]
    pub struct BackupIncludedDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
        pub ip_address: Option<String>,
    }

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "backup_exc_devices",
        plural = "BackupExcDevices",
        backend = "sqlite",
        policy = "open"
    )]
    pub struct BackupExcludedDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        #[backup(exclude)]
        #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
        pub ip_address: Option<String>,
    }

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "backup_red_devices",
        plural = "BackupRedDevices",
        backend = "sqlite",
        policy = "open"
    )]
    pub struct BackupRedactedDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[sortable]
        #[backup(redact)]
        #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
        pub ip_address: Option<String>,
    }

    #[tokio::test]
    async fn backup_roundtrip_include_preserves_and_exclude_redact_leave_null_until_rebuild() {
        let shadow_policy = |meta: &EntityMetadata| {
            meta.fields
                .iter()
                .find(|f| f.name == "ip_address__sort")
                .expect("shadow column")
                .backup_policy
        };
        assert_eq!(
            shadow_policy(BackupIncludedDevice::metadata()),
            ColumnBackupPolicy::Include
        );
        assert_eq!(
            shadow_policy(BackupExcludedDevice::metadata()),
            ColumnBackupPolicy::Exclude
        );
        assert_eq!(
            shadow_policy(BackupRedactedDevice::metadata()),
            ColumnBackupPolicy::Exclude
        );

        let entities = &[
            BackupIncludedDevice::metadata(),
            BackupExcludedDevice::metadata(),
            BackupRedactedDevice::metadata(),
        ];

        let source = sqlite_db(SchemaPolicy::Managed).await;
        apply_entities(&source, "v1_backup", entities, ApplyOptions::default()).await;
        BackupIncludedDevice::insert(
            &source,
            CreateBackupIncludedDeviceInput {
                ip_address: Some("192.0.2.5".to_string()),
            },
        )
        .await
        .unwrap();
        BackupExcludedDevice::insert(
            &source,
            CreateBackupExcludedDeviceInput {
                ip_address: Some("192.0.2.6".to_string()),
            },
        )
        .await
        .unwrap();
        BackupRedactedDevice::insert(
            &source,
            CreateBackupRedactedDeviceInput {
                ip_address: Some("192.0.2.7".to_string()),
            },
        )
        .await
        .unwrap();

        let src_schema = source.schema_snapshot("v1", entities);
        let mut snap = source.begin_consistent_snapshot().await.unwrap();
        let mut rows_by_table = BTreeMap::new();
        for desc in source.list_backup_entities(entities) {
            let rows = source.export_table_rows(&mut snap, &desc).await.unwrap();
            rows_by_table.insert(desc.table_name, rows);
        }
        drop(snap);

        // Restore into a fresh empty database.
        let dest = sqlite_db(SchemaPolicy::Managed).await;
        apply_entities(&dest, "v1_backup", entities, ApplyOptions::default()).await;
        let dest_schema = dest.schema_snapshot("v1", entities);
        dest.restore_backup_rows(
            &src_schema,
            &dest_schema,
            &mut rows_by_table,
            &RestoreContext::empty_database(),
        )
        .await
        .unwrap();

        // Include preserves shadow key immediately -> 0 mismatches!
        let inc_verify = dest
            .verify_sort_keys::<BackupIncludedDevice>()
            .await
            .unwrap();
        assert_eq!(inc_verify.scanned, 1);
        assert_eq!(inc_verify.mismatched, 0);

        // Exclude leaves both source and shadow NULL -> 0 mismatches (both NULL).
        let exc_rows = BackupExcludedDevice::find_all(&dest).await.unwrap();
        assert_eq!(exc_rows[0].ip_address, None);
        let exc_verify = dest
            .verify_sort_keys::<BackupExcludedDevice>()
            .await
            .unwrap();
        assert_eq!(exc_verify.scanned, 1);
        assert_eq!(exc_verify.mismatched, 0);

        // Redact restores redacted source text with NULL shadow -> mismatch until rebuild!
        let red_verify_before = dest
            .verify_sort_keys::<BackupRedactedDevice>()
            .await
            .unwrap();
        assert_eq!(red_verify_before.scanned, 1);
        assert_eq!(red_verify_before.mismatched, 1);
        let red_rebuilt = dest
            .rebuild_sort_keys::<BackupRedactedDevice>(SortKeyRebuildOptions::default())
            .await
            .unwrap();
        assert_eq!(red_rebuilt.updated, 1);
        let red_verify_after = dest
            .verify_sort_keys::<BackupRedactedDevice>()
            .await
            .unwrap();
        assert_eq!(red_verify_after.mismatched, 0);
    }

    // m2 + n1: MutationHook changes exclude internal shadow columns across insert/update/upsert/GraphQL
    // while keeping trailing fields aligned, and source ColumnDef precedes shadow ColumnDef.
    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[graphql_entity(
        table = "hook_clean_devices",
        plural = "HookCleanDevices",
        backend = "sqlite",
        upsert = "code",
        policy = "open"
    )]
    pub struct HookCleanDevice {
        #[primary_key]
        #[sortable]
        pub id: String,
        #[unique]
        #[sortable]
        pub code: String,
        #[sortable]
        #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
        pub ip_address: Option<String>,
        #[sortable]
        pub trailing_label: String,
    }

    mod hook_clean_schema {
        use super::*;
        schema_roots! {
            entities: [HookCleanDevice],
        }
    }

    #[tokio::test]
    async fn mutation_hook_changes_exclude_shadow_columns_and_preserve_field_alignment() {
        // n1: source ColumnDef MUST precede its shadow ColumnDef so rust_name lookups find source first.
        let cols = HookCleanDevice::columns();
        let src_pos = cols
            .iter()
            .position(|c| c.name == "ip_address")
            .expect("source ColumnDef");
        let shadow_pos = cols
            .iter()
            .position(|c| c.name == "ip_address__sort")
            .expect("shadow ColumnDef");
        assert!(
            src_pos < shadow_pos,
            "source ColumnDef ({src_pos}) must precede shadow ColumnDef ({shadow_pos})"
        );
        let first_by_rust_name = HookCleanDevice::metadata()
            .fields
            .iter()
            .find(|f| f.rust_name == "ip_address")
            .expect("ip_address field");
        assert_eq!(first_by_rust_name.name, "ip_address");

        let captured = Arc::new(Mutex::new(Vec::new()));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let mut db = Database::builder(pool)
            .schema_policy(SchemaPolicy::Managed)
            .build();
        db.set_mutation_hook(CapturingHook {
            events: captured.clone(),
        });
        apply_entities(
            &db,
            "v1_hook_clean",
            &[HookCleanDevice::metadata()],
            ApplyOptions::default(),
        )
        .await;

        // 1. Repository insert
        let created = HookCleanDevice::insert(
            &db,
            CreateHookCleanDeviceInput {
                code: "dev-1".to_string(),
                ip_address: Some("192.0.2.10".to_string()),
                trailing_label: "after-insert".to_string(),
            },
        )
        .await
        .unwrap();

        // 2. Repository update
        HookCleanDevice::update_by_id(
            &db,
            &created.id,
            UpdateHookCleanDeviceInput {
                code: None,
                ip_address: Some(Some("192.0.2.20".to_string())),
                trailing_label: Some("after-update".to_string()),
            },
        )
        .await
        .unwrap();

        // 3. Repository upsert (update branch)
        HookCleanDevice::upsert(
            &db,
            CreateHookCleanDeviceInput {
                code: "dev-1".to_string(),
                ip_address: Some("192.0.2.30".to_string()),
                trailing_label: "after-upsert".to_string(),
            },
        )
        .await
        .unwrap();

        // 4. GraphQL create & update
        let schema = hook_clean_schema::schema_builder(db.clone()).finish();
        let gql_create = schema
            .execute(
                Request::new(
                    r#"mutation {
                    createHookCleanDevice(input: {
                        code: "dev-2",
                        ipAddress: "10.0.0.5",
                        trailingLabel: "gql-create"
                    }) { hookCleanDevice { id } }
                }"#,
                )
                .data(AuthSubject::new("u1")),
            )
            .await;
        assert!(gql_create.errors.is_empty(), "{:?}", gql_create.errors);
        let gql_id =
            gql_create.data.into_json().unwrap()["createHookCleanDevice"]["hookCleanDevice"]["id"]
                .as_str()
                .unwrap()
                .to_string();

        let gql_update = schema
            .execute(
                Request::new(format!(
                    r#"mutation {{
                    updateHookCleanDevice(id: "{gql_id}", input: {{
                        ipAddress: "10.0.0.9",
                        trailingLabel: "gql-update"
                    }}) {{ hookCleanDevice {{ id }} }}
                }}"#
                ))
                .data(AuthSubject::new("u1")),
            )
            .await;
        assert!(gql_update.errors.is_empty(), "{:?}", gql_update.errors);

        // Verify shadow columns WERE written in SQL for all rows!
        let verify = db.verify_sort_keys::<HookCleanDevice>().await.unwrap();
        assert_eq!(verify.scanned, 2);
        assert_eq!(verify.mismatched, 0);

        // Inspect all captured MutationHook changes across all 5 writes:
        // - ip_address__sort must NEVER appear;
        // - ip_address and trailing_label must have their exact unshifted values!
        let guard = captured.lock().unwrap();
        assert!(
            guard.iter().all(|(field, _)| field != "ip_address__sort"),
            "internal shadow column leaked into MutationHook changes: {guard:?}"
        );
        let ips: Vec<&SqlValue> = guard
            .iter()
            .filter(|(f, _)| f == "ip_address")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(
            ips,
            vec![
                &SqlValue::String("192.0.2.10".to_string()),
                &SqlValue::String("192.0.2.20".to_string()),
                &SqlValue::String("192.0.2.30".to_string()),
                &SqlValue::String("10.0.0.5".to_string()),
                &SqlValue::String("10.0.0.9".to_string()),
            ]
        );
        let labels: Vec<&SqlValue> = guard
            .iter()
            .filter(|(f, _)| f == "trailing_label")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(
            labels,
            vec![
                &SqlValue::String("after-insert".to_string()),
                &SqlValue::String("after-update".to_string()),
                &SqlValue::String("after-upsert".to_string()),
                &SqlValue::String("gql-create".to_string()),
                &SqlValue::String("gql-update".to_string()),
            ]
        );
    }
}
