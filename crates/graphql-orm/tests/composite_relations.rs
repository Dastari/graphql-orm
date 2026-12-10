// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

use graphql_orm::async_graphql::{Schema, SimpleObject};
use graphql_orm::prelude::*;
use graphql_orm::sqlx::Row;

static QUERY_COUNT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(rename_fields = "PascalCase")]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "LegacyCardFile",
    plural = "LegacyCardFiles",
    schema_policy = "external_read_only",
    default_sort = "CardNo ASC"
)]
pub struct LegacyCardFile {
    #[primary_key]
    #[graphql(name = "CardNo")]
    #[graphql_orm(db_column = "CardNo")]
    #[filterable(type = "number")]
    #[sortable]
    pub card_no: i32,

    #[graphql(name = "CardCode")]
    #[graphql_orm(db_column = "CardCode")]
    #[filterable(type = "string")]
    pub card_code: String,

    #[graphql(name = "Name")]
    #[graphql_orm(db_column = "Name")]
    #[filterable(type = "string")]
    pub name: Option<String>,

    #[graphql(skip, name = "Contacts")]
    #[relation(
        target = "LegacyCardFileContact",
        from = "card_no",
        to = "CardNo",
        multiple,
        emit_fk = false
    )]
    pub contacts: Vec<LegacyCardFileContact>,
}

#[derive(
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(rename_fields = "PascalCase")]
#[graphql(complex)]
#[graphql_entity(
    backend = "sqlite",
    table = "LegacyCardFileContacts",
    plural = "LegacyCardFileContacts",
    schema_policy = "external_read_only",
    default_sort = "DName ASC"
)]
pub struct LegacyCardFileContact {
    #[primary_key]
    #[graphql(name = "CardNo")]
    #[graphql_orm(db_column = "CardNo")]
    #[filterable(type = "number")]
    #[sortable]
    pub card_no: i32,

    #[primary_key]
    #[graphql(name = "ContNo")]
    #[graphql_orm(db_column = "ContNo")]
    #[filterable(type = "number")]
    #[sortable]
    pub cont_no: i32,

    #[graphql(name = "DName")]
    #[graphql_orm(db_column = "DName")]
    #[filterable(type = "string")]
    #[sortable]
    pub display_name: Option<String>,

    pub payload: Option<String>,

    #[graphql(skip, name = "Details")]
    #[relation(
        target = "LegacyCardFileDetail",
        from = ["card_no", "cont_no"],
        to = ["CardNo", "ContNo"],
        multiple,
        emit_fk = false
    )]
    pub details: Vec<LegacyCardFileDetail>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(
    backend = "sqlite",
    table = "LegacyCardFileDetails",
    plural = "LegacyCardFileDetails",
    schema_policy = "external_read_only",
    default_sort = "CardNo ASC, ContNo ASC, LineNum ASC"
)]
pub struct LegacyCardFileDetail {
    #[primary_key]
    #[graphql(name = "CardNo")]
    #[graphql_orm(db_column = "CardNo")]
    #[filterable(type = "number")]
    #[sortable]
    pub card_no: i32,

    #[primary_key]
    #[graphql(name = "ContNo")]
    #[graphql_orm(db_column = "ContNo")]
    #[filterable(type = "number")]
    #[sortable]
    pub cont_no: i32,

    #[primary_key]
    #[graphql(name = "LineNum")]
    #[graphql_orm(db_column = "LineNum")]
    #[filterable(type = "number")]
    #[sortable]
    pub line_num: i16,

    #[graphql(name = "Type")]
    #[graphql_orm(db_column = "Type")]
    #[filterable(type = "string")]
    pub detail_type: Option<String>,

    #[graphql(name = "Value")]
    #[graphql_orm(db_column = "Value")]
    #[filterable(type = "string")]
    pub value: Option<String>,
}

impl graphql_orm::graphql::loaders::BatchLoadEntity<graphql_orm::SqliteBackend>
    for LegacyCardFileContact
{
    fn batch_column() -> &'static str {
        "CardNo"
    }

    fn batch_key_from_row(
        row: &graphql_orm::sqlx::sqlite::SqliteRow,
    ) -> Result<String, sqlx::Error> {
        row.try_get::<i32, _>("CardNo")
            .map(|value| value.to_string())
    }
}

impl graphql_orm::graphql::loaders::BatchLoadEntity<graphql_orm::SqliteBackend>
    for LegacyCardFileDetail
{
    fn batch_column() -> &'static str {
        "CardNo"
    }

    fn batch_key_from_row(
        row: &graphql_orm::sqlx::sqlite::SqliteRow,
    ) -> Result<String, sqlx::Error> {
        row.try_get::<i32, _>("CardNo")
            .map(|value| value.to_string())
    }
}

schema_roots! {
    backend: "sqlite",
    schema_policy: "external_read_only",
    query_custom_ops: [],
    entities: [LegacyCardFile, LegacyCardFileContact, LegacyCardFileDetail],
}

type TestSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

async fn setup_schema() -> Result<TestSchema, Box<dyn std::error::Error>> {
    setup_schema_with_wide_rows(0).await
}

async fn setup_schema_with_wide_rows(rows: i64) -> Result<TestSchema, Box<dyn std::error::Error>> {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;

    sqlx::query(
        "CREATE TABLE LegacyCardFile (
            CardNo INTEGER PRIMARY KEY,
            CardCode TEXT NOT NULL,
            Name TEXT NULL
        )",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "CREATE TABLE LegacyCardFileContacts (
            CardNo INTEGER NOT NULL,
            ContNo INTEGER NOT NULL,
            DName TEXT NULL,
            payload TEXT NULL,
            PRIMARY KEY (CardNo, ContNo)
        )",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "CREATE TABLE LegacyCardFileDetails (
            CardNo INTEGER NOT NULL,
            ContNo INTEGER NOT NULL,
            LineNum INTEGER NOT NULL,
            Type TEXT NULL,
            Value TEXT NULL,
            PRIMARY KEY (CardNo, ContNo, LineNum)
        )",
    )
    .execute(&pool)
    .await?;

    for (card_no, card_code, name) in [(1001, "ACME", "Acme Pty Ltd"), (1002, "GLOB", "Globex")] {
        sqlx::query("INSERT INTO LegacyCardFile (CardNo, CardCode, Name) VALUES (?, ?, ?)")
            .bind(card_no)
            .bind(card_code)
            .bind(name)
            .execute(&pool)
            .await?;
    }

    for (card_no, cont_no, display_name) in [
        (1001, 1, "Alice Admin"),
        (1001, 2, "Alex Accounts"),
        (1002, 1, "Bob Buyer"),
    ] {
        sqlx::query("INSERT INTO LegacyCardFileContacts (CardNo, ContNo, DName) VALUES (?, ?, ?)")
            .bind(card_no)
            .bind(cont_no)
            .bind(display_name)
            .execute(&pool)
            .await?;
    }

    for (card_no, cont_no, line_num, detail_type, value) in [
        (1001, 1, 1, "Email", "alice@example.test"),
        (1001, 1, 2, "Phone", "555-0101"),
        (1001, 2, 1, "Email", "accounts@example.test"),
        (1002, 1, 1, "Email", "bob@example.test"),
        (1002, 1, 2, "Phone", "555-0201"),
    ] {
        sqlx::query(
            "INSERT INTO LegacyCardFileDetails (CardNo, ContNo, LineNum, Type, Value)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(card_no)
        .bind(cont_no)
        .bind(line_num)
        .bind(detail_type)
        .bind(value)
        .execute(&pool)
        .await?;
    }

    if rows > 0 {
        sqlx::query("WITH RECURSIVE n(x) AS (SELECT 3 UNION ALL SELECT x+1 FROM n WHERE x < ?) INSERT INTO LegacyCardFileContacts SELECT 1001, x, printf('sort-%08d', ? - x), replace(hex(zeroblob(3328)), '0', 'x') FROM n")
            .bind(rows).bind(rows).execute(&pool).await?;
    }

    sqlx::query("CREATE INDEX contact_filter ON LegacyCardFileContacts(CardNo)")
        .execute(&pool)
        .await?;
    sqlx::query("CREATE INDEX contact_sort ON LegacyCardFileContacts(DName)")
        .execute(&pool)
        .await?;
    Ok(schema_builder(graphql_orm::db::Database::new(pool))
        .data(graphql_orm::graphql::auth::AuthSubject::new("test-user"))
        .finish())
}

#[tokio::test]
async fn nested_composite_relations_batch_without_n_plus_one()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let schema = setup_schema().await?;

    graphql_orm::graphql::orm::reset_query_count();

    let response = schema
        .execute(
            r#"
            query {
              legacyCardFiles(orderBy: [{ CardNo: ASC }]) {
                edges {
                  node {
                    CardNo
                    CardCode
                    Name
                    Contacts(
                      where: { DName: { ne: "Nobody" } }
                      orderBy: { ContNo: ASC }
                      page: { limit: 10, offset: 0 }
                    ) {
                      edges {
                        node {
                          CardNo
                          ContNo
                          DName
                          Details(
                            where: { Type: { eq: "Email" } }
                            orderBy: { LineNum: ASC }
                            page: { limit: 10, offset: 0 }
                          ) {
                            edges {
                              node { Type Value }
                            }
                            pageInfo { totalCount hasNextPage }
                          }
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

    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json()?;
    let cards = data["legacyCardFiles"]["edges"].as_array().unwrap();
    assert_eq!(cards.len(), 2);

    let first_contacts = cards[0]["node"]["Contacts"]["edges"].as_array().unwrap();
    assert_eq!(first_contacts.len(), 2);
    assert_eq!(
        first_contacts[0]["node"]["Details"]["edges"][0]["node"]["Value"].as_str(),
        Some("alice@example.test")
    );
    assert_eq!(
        first_contacts[1]["node"]["Details"]["edges"][0]["node"]["Value"].as_str(),
        Some("accounts@example.test")
    );

    let second_contacts = cards[1]["node"]["Contacts"]["edges"].as_array().unwrap();
    assert_eq!(second_contacts.len(), 1);
    assert_eq!(
        second_contacts[0]["node"]["Details"]["edges"][0]["node"]["Value"].as_str(),
        Some("bob@example.test")
    );

    assert!(
        graphql_orm::graphql::orm::query_count() <= 5,
        "expected batched contact and detail row/count queries, got {} instrumented queries",
        graphql_orm::graphql::orm::query_count()
    );

    Ok(())
}

#[test]
fn composite_relation_predicates_render_for_all_backends() {
    use graphql_orm::graphql::loaders::relation_key_filter;
    use graphql_orm::graphql::orm::{DatabaseBackend, SelectQuery, SqlValue, render_select_query};

    let keys = vec![
        vec![SqlValue::Int(1001), SqlValue::Int(1)],
        vec![SqlValue::Int(1001), SqlValue::Int(2)],
    ];

    let sqlite = render_select_query(
        DatabaseBackend::Sqlite,
        &SelectQuery {
            table: "LegacyCardFileDetails",
            columns: vec!["*".to_string()],
            filter: Some(relation_key_filter(&["CardNo", "ContNo"], &keys)),
            sorts: Vec::new(),
            pagination: None,
            count_only: false,
        },
    );
    assert!(
        sqlite
            .sql
            .contains("(CardNo = ? AND ContNo = ?) OR (CardNo = ? AND ContNo = ?)")
    );
    assert_eq!(sqlite.values.len(), 4);

    let postgres = render_select_query(
        DatabaseBackend::Postgres,
        &SelectQuery {
            table: "\"LegacyCardFileDetails\"",
            columns: vec!["*".to_string()],
            filter: Some(relation_key_filter(&["\"CardNo\"", "\"ContNo\""], &keys)),
            sorts: Vec::new(),
            pagination: None,
            count_only: false,
        },
    );
    assert!(postgres.sql.contains(
        "(\"CardNo\" = $1 AND \"ContNo\" = $2) OR (\"CardNo\" = $3 AND \"ContNo\" = $4)"
    ));

    let mssql = render_select_query(
        DatabaseBackend::Mssql,
        &SelectQuery {
            table: "[dbo].[LegacyCardFileDetails]",
            columns: vec!["*".to_string()],
            filter: Some(relation_key_filter(&["[CardNo]", "[ContNo]"], &keys)),
            sorts: Vec::new(),
            pagination: None,
            count_only: false,
        },
    );
    assert!(
        mssql
            .sql
            .contains("([CardNo] = @P1 AND [ContNo] = @P2) OR ([CardNo] = @P3 AND [ContNo] = @P4)")
    );
}

/// Reproducible release measurement; setup is excluded from the timings.
#[tokio::test]
#[ignore = "large relation performance fixture"]
async fn wide_relation_measurement() -> Result<(), Box<dyn std::error::Error>> {
    let schema = setup_schema_with_wide_rows(16_434).await?;
    for relation in [false, true] {
        for (name, selection) in [
            ("count_only", "pageInfo { totalCount }"),
            ("rows_only", "edges { node { CardNo ContNo DName } }"),
            (
                "both",
                "edges { node { CardNo ContNo DName } } pageInfo { totalCount hasNextPage }",
            ),
        ] {
            let query = if relation {
                format!(
                    "{{ legacyCardFiles(where: {{ CardNo: {{ eq: 1001 }} }}) {{ edges {{ node {{ Contacts(page: {{ limit: 1 }}) {{ {selection} }} }} }} }} }}"
                )
            } else {
                format!(
                    "{{ legacyCardFileContacts(where: {{ CardNo: {{ eq: 1001 }} }}, page: {{limit: 1}}) {{ {selection} }} }}"
                )
            };
            for iteration in 0..4 {
                graphql_orm::graphql::orm::reset_query_count();
                let start = std::time::Instant::now();
                let response = schema.execute(&query).await;
                let elapsed = start.elapsed();
                assert!(response.errors.is_empty(), "{:?}", response.errors);
                eprintln!(
                    "relation={relation} {name} iteration={iteration} elapsed_ms={:.3} statements={}",
                    elapsed.as_secs_f64() * 1000.0,
                    graphql_orm::graphql::orm::query_count()
                );
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn paginated_composite_relations_keep_each_parents_page_and_total()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let schema = setup_schema().await?;
    for (offset, limit, expected) in [
        (0, 1, vec![vec![1], vec![1]]),
        (1, 1, vec![vec![2], vec![]]),
        (20, 1, vec![vec![], vec![]]),
        (0, 0, vec![vec![], vec![]]),
    ] {
        graphql_orm::graphql::orm::reset_query_count();
        let response = schema
            .execute(format!(
                r#"{{
            legacyCardFiles(orderBy: [{{CardNo: ASC}}]) {{ edges {{ node {{
                Contacts(orderBy: {{ContNo: ASC}}, page: {{offset: {offset}, limit: {limit}}}) {{
                    edges {{ node {{ CardNo ContNo }} }}
                    pageInfo {{ totalCount hasNextPage hasPreviousPage }}
                }}
            }} }} }}
        }}"#
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        for (index, expected) in expected.iter().enumerate() {
            let page = &data["legacyCardFiles"]["edges"][index]["node"]["Contacts"];
            let actual: Vec<i64> = page["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|edge| edge["node"]["ContNo"].as_i64().unwrap())
                .collect();
            assert_eq!(&actual, expected);
            let total = if index == 0 { 2 } else { 1 };
            assert_eq!(page["pageInfo"]["totalCount"], total);
            assert_eq!(
                page["pageInfo"]["hasNextPage"],
                offset + (actual.len() as i64) < total
            );
            assert_eq!(page["pageInfo"]["hasPreviousPage"], offset > 0);
        }
        assert_eq!(
            graphql_orm::graphql::orm::query_count(),
            3,
            "one top-level row query and one relation row/count pair shared by both parents"
        );
    }
    Ok(())
}

#[tokio::test]
async fn connection_selection_omits_unused_statements() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let schema = setup_schema().await?;
    graphql_orm::graphql::orm::reset_query_count();
    let response = schema
        .execute("{ legacyCardFiles(page: {limit: 1}) { pageInfo { totalCount } } }")
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json()?["legacyCardFiles"]["pageInfo"]["totalCount"],
        2
    );
    assert_eq!(graphql_orm::graphql::orm::query_count(), 1);
    Ok(())
}

#[tokio::test]
async fn every_connection_selection_matches_full_answer() -> Result<(), Box<dyn std::error::Error>>
{
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let schema = setup_schema().await?;
    for relation in [false, true] {
        for (offset, limit) in [(0, 1), (1, 1), (20, 1), (0, 0), (0, 10)] {
            let execute_query = |selection: String| {
                if relation {
                    format!(
                        "{{ legacyCardFiles(where: {{CardNo: {{eq: 1001}}}}) {{edges {{node {{Contacts(orderBy: {{ContNo: ASC}}, page: {{offset: {offset}, limit: {limit}}}) {{ {selection} }} }} }} }} }}"
                    )
                } else {
                    format!(
                        "{{ legacyCardFileContacts(where: {{CardNo: {{eq: 1001}}}}, orderBy: [{{ContNo: ASC}}], page: {{offset: {offset}, limit: {limit}}}) {{ {selection} }} }}"
                    )
                }
            };
            let full = schema.execute(execute_query("edges {cursor node {ContNo}} pageInfo {totalCount hasNextPage hasPreviousPage startCursor endCursor}".into())).await;
            assert!(full.errors.is_empty(), "{:?}", full.errors);
            let full = full.data.into_json()?;
            let extract = |value: serde_json::Value| {
                if relation {
                    value["legacyCardFiles"]["edges"][0]["node"]["Contacts"].clone()
                } else {
                    value["legacyCardFileContacts"].clone()
                }
            };
            let full = extract(full);
            for mask in 1..64 {
                let rows = mask & 1 != 0;
                let count = mask & 2 != 0;
                let next = mask & 4 != 0;
                let start_cursor = mask & 8 != 0;
                let end_cursor = mask & 16 != 0;
                let cursors = start_cursor || end_cursor;
                let previous = mask & 32 != 0;
                let mut fields = Vec::new();
                if count {
                    fields.push("totalCount");
                }
                if next {
                    fields.push("hasNextPage");
                }
                if start_cursor {
                    fields.push("startCursor");
                }
                if end_cursor {
                    fields.push("endCursor");
                }
                if previous {
                    fields.push("hasPreviousPage");
                }
                let mut selection = String::new();
                if rows {
                    selection.push_str("e: edges {cursor node {ContNo}} ");
                }
                if !fields.is_empty() {
                    selection.push_str(&format!("p: pageInfo {{ {} }}", fields.join(" ")));
                }
                let query = format!(
                    "{} fragment Selected on LegacyCardFileContactConnection {{ ... on LegacyCardFileContactConnection {{ {selection} }} }}",
                    execute_query("...Selected".into())
                );
                graphql_orm::graphql::orm::reset_query_count();
                let response = schema.execute(query).await;
                assert!(response.errors.is_empty(), "{:?}", response.errors);
                let actual = extract(response.data.into_json()?);
                if rows {
                    assert_eq!(actual["e"], full["edges"], "mask={mask} offset={offset}");
                }
                for field in fields {
                    assert_eq!(
                        actual["p"][field], full["pageInfo"][field],
                        "{field} mask={mask} offset={offset}"
                    );
                }
                // Include the enclosing top-level row query for relation requests.
                let expected = i64::from(relation)
                    + i64::from(count)
                    + i64::from(rows || cursors || (next && !count));
                assert_eq!(
                    graphql_orm::graphql::orm::query_count() as i64,
                    expected,
                    "relation={relation} mask={mask}"
                );
            }
        }
    }
    let response = schema.execute("{ legacyCardFiles(page: {limit: 1}) { ...ConnectionFields } } fragment ConnectionFields on LegacyCardFileConnection { aliased: pageInfo { ... on PageInfo { totalCount } } }").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json()?["legacyCardFiles"]["aliased"]["totalCount"],
        2
    );
    Ok(())
}

#[tokio::test]
async fn partial_relation_selections_batch_and_partition_aliases()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let schema = setup_schema().await?;
    for selection in ["pageInfo {totalCount}", "edges {node {ContNo}}"] {
        graphql_orm::graphql::orm::reset_query_count();
        let response = schema.execute(format!("{{legacyCardFiles {{edges {{node {{Contacts(page: {{limit: 1}}) {{ {selection} }} }} }} }} }}")).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(
            graphql_orm::graphql::orm::query_count(),
            2,
            "one parent query and one batched relation statement"
        );
    }
    let response = schema.execute("{legacyCardFiles(where: {CardNo: {eq: 1001}}) {edges {node {c: Contacts(page: {limit: 1}) {pageInfo {totalCount}} r: Contacts(page: {limit: 1}) {edges {node {ContNo}}}}}}}").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json()?;
    let node = &data["legacyCardFiles"]["edges"][0]["node"];
    assert_eq!(node["c"]["pageInfo"]["totalCount"], 2);
    assert_eq!(node["r"]["edges"].as_array().unwrap().len(), 1);
    Ok(())
}
