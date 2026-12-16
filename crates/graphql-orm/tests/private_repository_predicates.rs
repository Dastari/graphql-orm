// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

//! Separate private repository predicates from authorized public GraphQL filters (#215).
//!
//! Proves:
//! 1. Private/unreadable filterable and sortable columns (`read = false`, `private`,
//!    `#[graphql(skip)]`) stay absent from public GraphQL `WhereInput`, `OrderByInput`,
//!    `KeysetOrderByInput`, SDL, and operation-catalog metadata; public queries trying
//!    to reference them are rejected before any SQL executes.
//! 2. Trusted Rust repository queries retain typed predicate and ordering capability
//!    on those private/repository-only columns (`EntityQuery`, `RepositoryQuery`,
//!    `keyset_page`, `aggregate`, `ReadPredicate::from_filter`), with repository-filter
//!    keyset cursor binding.
//! 3. Protected-but-public filterable/orderable columns enforce current `FieldPolicy`
//!    on every request across root list, nested `AND`/`OR`/`NOT`, relation pages,
//!    nested relation filters, GraphQL aliases, count-only queries, aggregates, and
//!    keyset cursor paths — with zero SQL executed when denied and immediate response
//!    to dynamic revocation on the same schema.

use graphql_orm::async_graphql::{Request, Response};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::ReadQueryObserver;
use graphql_orm::prelude::*;
use std::any::Any;
use std::collections::HashSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn field_name(camel: &str) -> String {
    if cfg!(graphql_orm_field_case = "pascal") {
        let mut chars = camel.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    } else if cfg!(graphql_orm_field_case = "snake") {
        let mut out = String::new();
        for (idx, ch) in camel.chars().enumerate() {
            if ch.is_uppercase() {
                if idx > 0 {
                    out.push('_');
                }
                for lower in ch.to_lowercase() {
                    out.push(lower);
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        camel.to_owned()
    }
}

fn root_name(camel: &str) -> String {
    if cfg!(graphql_orm_resolver_case = "pascal") {
        let mut chars = camel.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    } else if cfg!(graphql_orm_resolver_case = "snake") {
        let mut out = String::new();
        for (idx, ch) in camel.chars().enumerate() {
            if ch.is_uppercase() {
                if idx > 0 {
                    out.push('_');
                }
                for lower in ch.to_lowercase() {
                    out.push(lower);
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        camel.to_owned()
    }
}

fn arg_name(camel: &str) -> String {
    if cfg!(graphql_orm_argument_case = "pascal") {
        let mut chars = camel.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    } else if cfg!(graphql_orm_argument_case = "snake") {
        let mut out = String::new();
        for (idx, ch) in camel.chars().enumerate() {
            if ch.is_uppercase() {
                if idx > 0 {
                    out.push('_');
                }
                for lower in ch.to_lowercase() {
                    out.push(lower);
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else {
        camel.to_owned()
    }
}

fn str_eq(value: &str) -> StringFilter {
    StringFilter {
        eq: Some(value.to_owned()),
        ..Default::default()
    }
}

fn sdl_block(sdl: &str, header: &str) -> String {
    let start = sdl
        .find(header)
        .unwrap_or_else(|| panic!("missing SDL block `{header}` in:\n{sdl}"));
    let rest = &sdl[start + header.len()..];
    let end = rest
        .find("\n}")
        .unwrap_or_else(|| panic!("unterminated SDL block `{header}`"));
    rest[..end].to_owned()
}

#[derive(Clone, Default)]
struct DynamicFieldPolicy {
    denied: Arc<Mutex<HashSet<&'static str>>>,
    calls: Arc<AtomicUsize>,
}

impl DynamicFieldPolicy {
    fn deny(&self, key: &'static str) {
        self.denied.lock().unwrap().insert(key);
    }

    fn allow(&self, key: &'static str) {
        self.denied.lock().unwrap().remove(key);
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn reset_calls(&self) {
        self.calls.store(0, Ordering::SeqCst);
    }
}

impl FieldPolicy for DynamicFieldPolicy {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        policy: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let Some(key) = policy else {
                return Ok(true);
            };
            Ok(!self.denied.lock().unwrap().contains(key))
        })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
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
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Clone, Default)]
struct RecordingReadObserver {
    queries: Arc<Mutex<Vec<String>>>,
}

impl RecordingReadObserver {
    fn count(&self) -> usize {
        self.queries.lock().unwrap().len()
    }

    fn count_touching(&self, table: &str) -> usize {
        self.queries
            .lock()
            .unwrap()
            .iter()
            .filter(|sql| sql.contains(table))
            .count()
    }

    fn clear(&self) {
        self.queries.lock().unwrap().clear();
    }
}

impl ReadQueryObserver for RecordingReadObserver {
    fn on_read(&self, sql: &str, _fetched_rows: usize) {
        self.queries.lock().unwrap().push(sql.to_owned());
    }
}

mod fixture {
    use graphql_orm::async_graphql::SimpleObject;
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "custody_records",
        plural = "CustodyRecords",
        auth = "none",
        default_sort = "id ASC",
        keyset = "id asc",
        aggregate = true
    )]
    pub struct CustodyRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,

        #[filterable(type = "string")]
        pub folder_id: String,

        /// Exact issue #215 reproducer: private tenant/source tag marked
        /// `read = false, order = false, subscribe = false` and `#[graphql(skip)]`,
        /// retaining typed Rust repository filtering only.
        #[graphql(skip)]
        #[graphql_orm(read = false, order = false, subscribe = false)]
        #[filterable(type = "string")]
        pub source_tag: String,

        /// Derive-owned unreadable filterable column (without `#[graphql(skip)]`),
        /// also separated from public GraphQL `WhereInput`.
        #[graphql_orm(read = false, order = false, subscribe = false)]
        #[filterable(type = "string")]
        pub custody_key: String,

        /// Unreadable repository-only sortable column.
        #[graphql(skip)]
        #[graphql_orm(read = false, filter = false, subscribe = false)]
        #[sortable]
        pub internal_rank: i32,

        /// Private column explicitly granted repository-only typed filtering & ordering.
        #[graphql_orm(private, filter = "repository", order = "repository")]
        #[filterable(type = "string")]
        #[sortable]
        pub private_partition: String,

        /// Readable column explicitly restricted to repository-only filtering & ordering.
        #[graphql_orm(filter = "repository", order = "repository")]
        #[filterable(type = "string")]
        #[sortable]
        pub repo_filtered_label: String,

        /// Unreadable column explicitly opted into public GraphQL filtering & ordering.
        #[graphql_orm(read = false, filter = "public", order = "public")]
        #[filterable(type = "string")]
        #[sortable]
        pub public_lookup_token: String,

        /// Declared protected-but-public filterable & sortable column.
        #[graphql_orm(read_policy = "custody.protected_note")]
        #[filterable(type = "string")]
        #[sortable]
        pub protected_note: String,

        #[filterable(type = "string")]
        #[sortable]
        pub label: String,
    }

    impl BatchLoadEntity for CustodyRecord {
        fn batch_column() -> &'static str {
            "folder_id"
        }

        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "folder_id")
        }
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
    #[graphql_entity(
        backend = "sqlite",
        table = "custody_folders",
        plural = "CustodyFolders",
        auth = "none",
        default_sort = "id ASC"
    )]
    pub struct CustodyFolder {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,

        #[filterable(type = "string")]
        #[sortable]
        pub name: String,

        #[graphql(skip)]
        #[serde(default)]
        #[relation(
            target = "CustodyRecord",
            from = "id",
            to = "folder_id",
            multiple,
            filter,
            emit_fk = false
        )]
        pub records: Vec<CustodyRecord>,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [CustodyFolder, CustodyRecord],
    }
}

async fn setup_db() -> (Database, DynamicFieldPolicy, RecordingReadObserver) {
    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let target = SchemaModel::from_entities(&[
        fixture::CustodyFolder::metadata(),
        fixture::CustodyRecord::metadata(),
    ]);
    let plan = build_migration_plan(
        DatabaseBackend::Sqlite,
        &SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        },
        &target,
    );
    for statement in &plan.statements {
        graphql_orm::sqlx::query(statement)
            .execute(db.pool())
            .await
            .unwrap();
    }
    for sql in [
        "INSERT INTO custody_folders (id, name) VALUES ('f1', 'Alpha Folder'), ('f2', 'Beta Folder')",
        "INSERT INTO custody_records (id, folder_id, source_tag, custody_key, internal_rank, private_partition, repo_filtered_label, public_lookup_token, protected_note, label) VALUES \
         ('r1', 'f1', 'tenant-alpha', 'ck-100', 30, 'part-a', 'repo-lbl-1', 'tok-1', 'classified-one', 'First'), \
         ('r2', 'f1', 'tenant-beta',  'ck-200', 10, 'part-b', 'repo-lbl-2', 'tok-2', 'classified-two', 'Second'), \
         ('r3', 'f2', 'tenant-alpha', 'ck-300', 20, 'part-a', 'repo-lbl-3', 'tok-3', 'classified-three', 'Third')",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(db.pool())
            .await
            .unwrap();
    }
    let policy = DynamicFieldPolicy::default();
    db.set_field_policy(policy.clone());
    let observer = RecordingReadObserver::default();
    let db = db.with_read_query_observer(observer.clone());
    (db, policy, observer)
}

fn subject() -> AuthSubject {
    AuthSubject::new("fixture-principal")
}

fn refused(response: &Response) -> bool {
    !response.errors.is_empty()
}

#[tokio::test]
async fn private_repository_columns_are_absent_from_public_graphql_sdl_catalog_and_queries() {
    let (db, _policy, observer) = setup_db().await;
    let schema = fixture::schema_builder(db).finish();
    let sdl = schema.sdl();

    // 1. Public SDL must not expose private/unreadable filter or order columns.
    let object_sdl = sdl_block(&sdl, "type CustodyRecord {");
    let where_sdl = sdl_block(&sdl, "input CustodyRecordWhereInput {");
    let order_sdl = sdl_block(&sdl, "input CustodyRecordOrderByInput {");
    let keyset_order_sdl = sdl_block(&sdl, "input CustodyRecordKeysetOrderByInput {");

    for hidden in [
        "sourceTag",
        "custodyKey",
        "internalRank",
        "privatePartition",
    ] {
        let name = field_name(hidden);
        assert!(
            !object_sdl.contains(&name),
            "private column `{name}` leaked into CustodyRecord object:\n{object_sdl}"
        );
        assert!(
            !where_sdl.contains(&name),
            "private column `{name}` leaked into CustodyRecordWhereInput:\n{where_sdl}"
        );
        assert!(
            !order_sdl.contains(&name),
            "private column `{name}` leaked into CustodyRecordOrderByInput:\n{order_sdl}"
        );
        assert!(
            !keyset_order_sdl.contains(&name),
            "private column `{name}` leaked into CustodyRecordKeysetOrderByInput:\n{keyset_order_sdl}"
        );
    }

    // Readable field with `filter = "repository", order = "repository"` stays on the
    // GraphQL object but stays absent from WhereInput, OrderByInput, and KeysetOrderByInput.
    let repo_filtered_name = field_name("repoFilteredLabel");
    assert!(object_sdl.contains(&repo_filtered_name));
    assert!(!where_sdl.contains(&repo_filtered_name));
    assert!(!order_sdl.contains(&repo_filtered_name));
    assert!(!keyset_order_sdl.contains(&repo_filtered_name));

    // Unreadable field with explicit `filter = "public", order = "public"` stays off
    // the GraphQL object while appearing in WhereInput and OrderByInput.
    let public_lookup_name = field_name("publicLookupToken");
    assert!(!object_sdl.contains(&public_lookup_name));
    assert!(where_sdl.contains(&public_lookup_name));
    assert!(order_sdl.contains(&public_lookup_name));
    assert!(!keyset_order_sdl.contains(&public_lookup_name));

    // Protected-but-public column stays present in public SDL.
    let protected_name = field_name("protectedNote");
    assert!(where_sdl.contains(&protected_name));
    assert!(order_sdl.contains(&protected_name));

    // 2. Operation catalog must not expose private/unreadable filter or order columns.
    let catalog = fixture::graphql_orm_semantic_catalog();
    let entity = catalog
        .entities
        .iter()
        .find(|e| e.entity_name == "CustodyRecord")
        .expect("CustodyRecord in semantic catalog");
    for hidden in [
        "sourceTag",
        "custodyKey",
        "internalRank",
        "privatePartition",
    ] {
        let name = field_name(hidden);
        assert!(
            !entity.fields.iter().any(|f| f.field_name == name),
            "private column `{name}` leaked into semantic catalog fields"
        );
        assert!(
            !entity
                .generated_input_members
                .iter()
                .any(|m| m.field_name == name
                    && matches!(
                        m.kind,
                        GraphqlGeneratedInputKind::Where
                            | GraphqlGeneratedInputKind::OrderBy
                            | GraphqlGeneratedInputKind::KeysetOrderBy
                    )),
            "private column `{name}` leaked into generated_input_members"
        );
    }
    let repo_filtered_semantic = entity
        .fields
        .iter()
        .find(|f| f.field_name == repo_filtered_name)
        .expect("readable repo-filtered field remains in semantic catalog");
    assert!(
        repo_filtered_semantic.filter_input.is_none(),
        "repository-only filterable field must have no public semantic filter_input"
    );
    assert!(
        !repo_filtered_semantic.sortable,
        "repository-only sortable field must have semantic sortable = false"
    );

    // 3. Public GraphQL queries attempting to filter/order/count by private columns
    //    must be rejected at validation time with ZERO SQL executed.
    let r_list = root_name("custodyRecords");
    let r_keyset = root_name("custodyRecordsKeyset");
    let r_agg = root_name("custodyRecordsAggregate");
    let r_folder = root_name("custodyFolder");
    let r_folders = root_name("custodyFolders");
    let a_where = arg_name("where");
    let a_order = arg_name("orderBy");
    let a_page = arg_name("page");
    let a_group_by = arg_name("groupBy");
    let a_metrics = arg_name("metrics");
    let a_group_limit = arg_name("groupLimit");
    let a_id = arg_name("id");
    let f_source = field_name("sourceTag");
    let f_custody = field_name("custodyKey");
    let f_rank = field_name("internalRank");
    let f_and = field_name("and");
    let f_eq = field_name("eq");
    let f_page_info = field_name("pageInfo");
    let f_total_count = field_name("totalCount");
    let f_edges = field_name("edges");
    let f_node = field_name("node");
    let f_id = field_name("id");
    let f_records = field_name("records");
    let f_metrics = field_name("metrics");
    let f_value = field_name("value");
    let f_operator = field_name("operator");

    let rejected_queries = [
        // Root list filter + count-only inference probe
        format!(
            "{{ {r_list}({a_where}: {{ {f_source}: {{ {f_eq}: \"tenant-alpha\" }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
        // Derive-owned read=false filter probe
        format!(
            "{{ {r_list}({a_where}: {{ {f_custody}: {{ {f_eq}: \"ck-100\" }} }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
        // Nested AND inference probe
        format!(
            "{{ {r_list}({a_where}: {{ {f_and}: [{{ {f_source}: {{ {f_eq}: \"tenant-alpha\" }} }}] }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
        // OrderBy probe on repository-only sortable column
        format!(
            "{{ {r_list}({a_order}: [{{ {f_rank}: ASC }}]) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
        // Keyset probe (KeysetPageInput uses fixed camelCase `limit`/`after`)
        format!(
            "{{ {r_keyset}({a_where}: {{ {f_source}: {{ {f_eq}: \"tenant-alpha\" }} }}, {a_page}: {{ limit: 2 }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
        // Aggregate probe
        format!(
            "{{ {r_agg}({a_where}: {{ {f_source}: {{ {f_eq}: \"tenant-alpha\" }} }}, {a_group_by}: [], {a_metrics}: [{{ {f_operator}: COUNT }}], {a_group_limit}: 10) {{ {f_metrics} {{ {f_value} }} }} }}"
        ),
        // Relation page probe
        format!(
            "{{ {r_folder}({a_id}: \"f1\") {{ {f_records}({a_where}: {{ {f_source}: {{ {f_eq}: \"tenant-alpha\" }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }} }}"
        ),
        // Nested relation filter probe
        format!(
            "{{ {r_folders}({a_where}: {{ {f_records}: {{ {f_source}: {{ {f_eq}: \"tenant-alpha\" }} }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
    ];

    for query in &rejected_queries {
        observer.clear();
        let response = schema.execute(Request::new(query).data(subject())).await;
        assert!(
            refused(&response),
            "public GraphQL query referencing private column must be rejected: {query}"
        );
        assert_eq!(
            observer.count(),
            0,
            "rejected private-column query must execute zero SQL: {query}"
        );
    }
}

#[tokio::test]
async fn trusted_repository_queries_retain_typed_private_predicates_and_ordering() {
    let (db, _policy, _observer) = setup_db().await;

    // 1. EntityQuery typed filter on `source_tag` (`read = false` + `#[graphql(skip)]`)
    let alpha_rows = EntityQuery::<fixture::CustodyRecord>::new()
        .filter(&fixture::CustodyRecordWhereInput {
            source_tag: Some(str_eq("tenant-alpha")),
            ..Default::default()
        })
        .order_by(&fixture::CustodyRecordOrderByInput {
            internal_rank: Some(OrderDirection::Asc),
            ..Default::default()
        })
        .fetch_all(&db)
        .await
        .unwrap();
    let alpha_ids: Vec<&str> = alpha_rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(alpha_ids, vec!["r3", "r1"]);

    // 2. RepositoryQuery typed filter on `custody_key` (`read = false`, no `#[graphql(skip)]`)
    let ck_rows = RepositoryQuery::<
        fixture::CustodyRecord,
        fixture::CustodyRecordWhereInput,
        fixture::CustodyRecordOrderByInput,
    >::new(&db)
    .filter(fixture::CustodyRecordWhereInput {
        custody_key: Some(StringFilter {
            in_list: Some(vec!["ck-200".into(), "ck-300".into()]),
            ..Default::default()
        }),
        ..Default::default()
    })
    .order_by(fixture::CustodyRecordOrderByInput {
        internal_rank: Some(OrderDirection::Desc),
        ..Default::default()
    })
    .fetch_all()
    .await
    .unwrap();
    let ck_ids: Vec<&str> = ck_rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ck_ids, vec!["r3", "r2"]);

    // 3. Keyset pagination with repository-only filter binds cursor to the private predicate
    let alpha_filter = fixture::CustodyRecordWhereInput {
        source_tag: Some(str_eq("tenant-alpha")),
        ..Default::default()
    };
    let beta_filter = fixture::CustodyRecordWhereInput {
        source_tag: Some(str_eq("tenant-beta")),
        ..Default::default()
    };
    let page1 = fixture::CustodyRecord::keyset_page(
        &db,
        alpha_filter.clone(),
        KeysetPageInput {
            limit: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(page1.edges.len(), 1);
    assert_eq!(page1.edges[0].node.id, "r1");
    let cursor = page1.page_info.end_cursor.clone().unwrap();

    // Resuming with the same private filter succeeds and yields r3.
    let page2 = fixture::CustodyRecord::keyset_page(
        &db,
        alpha_filter,
        KeysetPageInput {
            after: Some(cursor.clone()),
            limit: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(page2.edges.len(), 1);
    assert_eq!(page2.edges[0].node.id, "r3");

    // Replaying that cursor under a different private filter must fail!
    let cross_tenant = fixture::CustodyRecord::keyset_page(
        &db,
        beta_filter,
        KeysetPageInput {
            after: Some(cursor),
            limit: Some(1),
            ..Default::default()
        },
    )
    .await;
    assert!(
        cross_tenant.is_err(),
        "keyset cursor issued under one repository-only filter must be refused under another"
    );

    // 4. ReadPredicate::from_filter works directly on the private filterable column.
    let predicate =
        ReadPredicate::from_filter::<DefaultBackend, _>(&fixture::CustodyRecordWhereInput {
            source_tag: Some(str_eq("tenant-beta")),
            ..Default::default()
        })
        .unwrap();
    let visible = EntityQuery::<fixture::CustodyRecord>::new()
        .with_read_visibility(&ReadVisibility::Complete(predicate))
        .unwrap()
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, "r2");

    // 5. Typed aggregate with repository-only filter returns exact count.
    let agg_rows = fixture::CustodyRecord::aggregate(&db)
        .filter(fixture::CustodyRecordWhereInput {
            source_tag: Some(str_eq("tenant-alpha")),
            ..Default::default()
        })
        .count_rows()
        .unwrap()
        .fetch()
        .await
        .unwrap();
    assert_eq!(agg_rows.len(), 1);
    assert_eq!(agg_rows[0].metrics[0].value, AggregateValue::Count(2));

    // 6. Explicit `private, filter = "repository", order = "repository"` and
    //    readable `filter = "repository", order = "repository"` columns work in Rust.
    let part_rows = EntityQuery::<fixture::CustodyRecord>::new()
        .filter(&fixture::CustodyRecordWhereInput {
            private_partition: Some(str_eq("part-a")),
            repo_filtered_label: Some(StringFilter {
                in_list: Some(vec!["repo-lbl-1".into(), "repo-lbl-3".into()]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .order_by(&fixture::CustodyRecordOrderByInput {
            repo_filtered_label: Some(OrderDirection::Desc),
            ..Default::default()
        })
        .fetch_all(&db)
        .await
        .unwrap();
    let part_ids: Vec<&str> = part_rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(part_ids, vec!["r3", "r1"]);

    // 7. `ColumnDef` keeps public `is_filterable`/`is_sortable` false for readable
    //    repository-only fields so `RuntimeSchema::from_static_entities` never leaks them.
    let repo_lbl_col = fixture::CustodyRecord::columns()
        .iter()
        .find(|c| c.rust_name == "repo_filtered_label")
        .expect("repo_filtered_label column");
    assert!(!repo_lbl_col.is_filterable);
    assert!(!repo_lbl_col.is_sortable);
}

#[tokio::test]
async fn protected_public_filter_enforces_current_field_policy_with_zero_sql_on_denial() {
    let (db, policy, observer) = setup_db().await;
    let schema = fixture::schema_builder(db).finish();

    let r_list = root_name("custodyRecords");
    let r_keyset = root_name("custodyRecordsKeyset");
    let r_agg = root_name("custodyRecordsAggregate");
    let r_folder = root_name("custodyFolder");
    let r_folders = root_name("custodyFolders");
    let a_where = arg_name("where");
    let a_order = arg_name("orderBy");
    let a_page = arg_name("page");
    let a_group_by = arg_name("groupBy");
    let a_metrics = arg_name("metrics");
    let a_group_limit = arg_name("groupLimit");
    let a_id = arg_name("id");
    let f_protected = field_name("protectedNote");
    let f_label = field_name("label");
    let f_and = field_name("and");
    let f_or = field_name("or");
    let f_not = field_name("not");
    let f_eq = field_name("eq");
    let f_page_info = field_name("pageInfo");
    let f_total_count = field_name("totalCount");
    let f_end_cursor = field_name("endCursor");
    let f_edges = field_name("edges");
    let f_node = field_name("node");
    let f_id = field_name("id");
    let f_records = field_name("records");
    let f_limit = field_name("limit");
    let f_metrics = field_name("metrics");
    let f_value = field_name("value");
    let f_operator = field_name("operator");

    // First obtain a valid keyset cursor while policy allows `custody.protected_note`.
    // Note: `KeysetPageInput` uses fixed camelCase (`limit`, `after`).
    let keyset_init_query = format!(
        "{{ {r_keyset}({a_where}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}, {a_order}: [{{ {f_protected}: ASC }}], {a_page}: {{ limit: 1 }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} {f_page_info} {{ {f_end_cursor} }} }} }}"
    );
    let init_resp = schema
        .execute(Request::new(&keyset_init_query).data(subject()))
        .await;
    assert!(init_resp.errors.is_empty(), "{:?}", init_resp.errors);
    let init_json = init_resp.data.into_json().unwrap();
    let cursor = init_json[&r_keyset][&f_page_info][&f_end_cursor]
        .as_str()
        .expect("endCursor")
        .to_owned();

    // All root-level probes (must execute ZERO SQL when denied).
    let root_probes = [
        // Direct filter + count-only
        format!(
            "{{ {r_list}({a_where}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
        // Nested AND
        format!(
            "{{ {r_list}({a_where}: {{ {f_and}: [{{ {f_label}: {{ {f_eq}: \"First\" }} }}, {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}] }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
        // Nested OR
        format!(
            "{{ {r_list}({a_where}: {{ {f_or}: [{{ {f_label}: {{ {f_eq}: \"First\" }} }}, {{ {f_protected}: {{ {f_eq}: \"classified-two\" }} }}] }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
        // Nested NOT
        format!(
            "{{ {r_list}({a_where}: {{ {f_not}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
        // GraphQL field aliases + count-only
        format!(
            "{{ aliasedList: {r_list}({a_where}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}) {{ pi: {f_page_info} {{ tc: {f_total_count} }} }} }}"
        ),
        // Root orderBy
        format!(
            "{{ {r_list}({a_order}: [{{ {f_protected}: DESC }}], {a_page}: {{ {f_limit}: 1 }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
        // Nested relation filter from parent root
        format!(
            "{{ {r_folders}({a_where}: {{ {f_records}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }}"
        ),
        // Aggregate with protected filter
        format!(
            "{{ {r_agg}({a_where}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}, {a_group_by}: [], {a_metrics}: [{{ {f_operator}: COUNT }}], {a_group_limit}: 10) {{ {f_metrics} {{ {f_value} }} }} }}"
        ),
        // Keyset cursor continuation with protected filter + runtime orderBy
        format!(
            "{{ {r_keyset}({a_where}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}, {a_order}: [{{ {f_protected}: ASC }}], {a_page}: {{ after: \"{cursor}\", limit: 1 }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
        // Keyset with runtime orderBy on protected field only (no where)
        format!(
            "{{ {r_keyset}({a_order}: [{{ {f_protected}: ASC }}], {a_page}: {{ limit: 1 }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }}"
        ),
    ];

    // 1. While allowed, every probe invokes FieldPolicy and succeeds.
    for probe in &root_probes {
        policy.reset_calls();
        let allowed = schema.execute(Request::new(probe).data(subject())).await;
        assert!(allowed.errors.is_empty(), "{probe}: {:?}", allowed.errors);
        assert!(
            policy.call_count() > 0,
            "FieldPolicy must be invoked on allowed request: {probe}"
        );
    }

    // 2. Revoke dynamically on the SAME schema: every root probe must fail with ZERO SQL.
    policy.deny("custody.protected_note");
    for probe in &root_probes {
        observer.clear();
        policy.reset_calls();
        let denied = schema.execute(Request::new(probe).data(subject())).await;
        assert!(
            refused(&denied),
            "revoked FieldPolicy must refuse protected filter/order: {probe}"
        );
        assert!(
            policy.call_count() > 0,
            "FieldPolicy must be invoked on denied request: {probe}"
        );
        assert_eq!(
            observer.count(),
            0,
            "denied protected filter/order must execute ZERO SQL: {probe}"
        );
    }

    // 3. Relation page probes (filter, nested NOT, alias, orderBy): zero SQL touches `custody_records` when denied.
    let relation_probes = [
        format!(
            "{{ {r_folder}({a_id}: \"f1\") {{ {f_records}({a_where}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }}) {{ {f_page_info} {{ {f_total_count} }} }} }} }}"
        ),
        format!(
            "{{ {r_folder}({a_id}: \"f1\") {{ relAlias: {f_records}({a_where}: {{ {f_not}: {{ {f_protected}: {{ {f_eq}: \"classified-one\" }} }} }}) {{ pi: {f_page_info} {{ tc: {f_total_count} }} }} }} }}"
        ),
        format!(
            "{{ {r_folder}({a_id}: \"f1\") {{ {f_records}({a_order}: {{ {f_protected}: DESC }}, {a_page}: {{ {f_limit}: 1 }}) {{ {f_edges} {{ {f_node} {{ {f_id} }} }} }} }} }}"
        ),
    ];

    for probe in &relation_probes {
        observer.clear();
        let denied = schema.execute(Request::new(probe).data(subject())).await;
        assert!(
            refused(&denied),
            "revoked FieldPolicy must refuse relation page filter/order: {probe}"
        );
        assert_eq!(
            observer.count_touching("custody_records"),
            0,
            "denied relation page filter/order must execute ZERO SQL against custody_records: {probe}"
        );
    }

    // 4. Re-grant dynamically on the SAME schema: relation pages and root queries succeed again immediately.
    policy.allow("custody.protected_note");
    for probe in &relation_probes {
        let allowed = schema.execute(Request::new(probe).data(subject())).await;
        assert!(
            allowed.errors.is_empty(),
            "re-granted FieldPolicy must allow relation probe: {probe}: {:?}",
            allowed.errors
        );
    }
}
