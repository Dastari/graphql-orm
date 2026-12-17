//! The object, its metadata and every operation returning it must agree.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::async_graphql::{ComplexObject, SimpleObject};
use graphql_orm::futures::StreamExt;
use graphql_orm::graphql::orm::{GraphqlAggregateOperator, GraphqlGeneratedInputKind};
use graphql_orm::prelude::*;

macro_rules! record {
    ($name:ident, $table:literal, $plural:literal, $(#[$attr:meta])*) => {
        #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
        $(#[$attr])*
        #[graphql_entity(
            backend = "sqlite", table = $table, plural = $plural, auth = "none",
            aggregate = true, keyset = "output_only asc, id asc"
        )]
        struct $name {
            #[primary_key]
            #[graphql_orm(auto_generated = false)]
            #[filterable(type = "string")]
            #[sortable]
            id: String,
            #[filterable(type = "string")]
            #[subscription_filterable]
            label: String,
            #[graphql(skip)]
            skipped: String,
            #[graphql(skip = true)]
            skip_true: String,
            #[graphql(skip_output)]
            #[graphql_orm(order = "public")]
            #[sortable]
            output_only: String,
            #[graphql(skip_output)]
            #[graphql_orm(read = true)]
            output_explicit_read: String,
            #[graphql(skip_output = true)]
            #[graphql_orm(read = false)]
            hidden: String,
            #[graphql(skip)]
            #[graphql_orm(read = true)]
            explicit_read: String,
            #[graphql(skip = false)]
            skip_false: String,
            #[graphql(skip_output = false)]
            output_false: String,
            #[graphql_orm(skip_input)]
            read_only: String,
            #[graphql(skip_output)]
            #[graphql_orm(version = "managed", default = "0")]
            revision: i64,
        }
    };
}

record!(Plain, "plain_rows", "Plains",);
record!(Composed, "composed_rows", "Composeds", #[graphql_orm(object_fields)]);
record!(Delegated, "delegated_rows", "Delegateds", #[derive(SimpleObject)] #[graphql(complex)]);

#[ComplexObject]
impl Delegated {}

#[graphql_object_fields]
impl Composed {
    async fn uppercase(&self) -> graphql_orm::async_graphql::Result<String> {
        Ok(self.label.to_uppercase())
    }
}

schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [Plain, Composed, Delegated],
}

const HIDDEN: &[&str] = &[
    "skipped",
    "skipTrue",
    "outputOnly",
    "outputExplicitRead",
    "hidden",
    "explicitRead",
    "revision",
];
const PUBLIC: &[&str] = &["id", "label", "skipFalse", "outputFalse", "readOnly"];

fn block<'a>(sdl: &'a str, header: &str) -> &'a str {
    sdl.split_once(&format!("{header} {{\n"))
        .unwrap_or_else(|| panic!("missing {header} in {sdl}"))
        .1
        .split_once("\n}")
        .unwrap()
        .0
}

#[test]
fn catalogues_and_signatures_match_scalar_readability() {
    use GraphqlAggregateOperator::{Count, Max, Min};
    use GraphqlGeneratedInputKind::{Create, Update};
    for (metadata, semantic, operations, search) in [
        (
            Plain::metadata(),
            Plain::graphql_semantic_metadata(),
            Plain::generated_graphql_operations(),
            Plain::__GOM_SEARCH_DOCUMENT_FIELD_NAMES,
        ),
        (
            Composed::metadata(),
            Composed::graphql_semantic_metadata(),
            Composed::generated_graphql_operations(),
            Composed::__GOM_SEARCH_DOCUMENT_FIELD_NAMES,
        ),
        (
            Delegated::metadata(),
            Delegated::graphql_semantic_metadata(),
            Delegated::generated_graphql_operations(),
            Delegated::__GOM_SEARCH_DOCUMENT_FIELD_NAMES,
        ),
    ] {
        let semantic = semantic.unwrap();
        assert!(semantic.record_version.is_none());
        for &name in HIDDEN.iter().chain(PUBLIC) {
            let readable = PUBLIC.contains(&name);
            let field = metadata.fields.iter().find(|f| f.api_name == name).unwrap();
            assert_eq!(field.is_readable, readable, "{name}");
            assert_eq!(search.contains(&field.rust_name), readable, "{name}");
            let entry = semantic.fields.iter().find(|f| f.field_name == name);
            assert_eq!(entry.is_some(), readable, "{name}");
            if let Some(entry) = entry {
                assert!(entry.selectable);
                assert_eq!(entry.aggregate_operators, [Count, Min, Max]);
            }
            let signature = operations[0].schema_signature();
            let line = signature
                .lines()
                .find(|line| line.contains(&format!("field graphql=\"{name}\"")))
                .unwrap();
            assert!(line.contains(&format!(" output={readable} ")), "{line}");
        }
        for kind in [Create, Update] {
            for name in ["outputOnly", "outputExplicitRead"] {
                assert!(
                    semantic
                        .generated_input_members
                        .iter()
                        .any(|m| m.kind == kind && m.field_name == name),
                    "{name}"
                );
            }
        }
    }
}

#[tokio::test]
async fn every_output_path_rejects_skipped_columns_before_execution() {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let plan = db
        .schema()
        .plan_migration_to_entities(
            "init",
            "scalar visibility",
            &[
                Plain::metadata(),
                Composed::metadata(),
                Delegated::metadata(),
            ],
        )
        .await
        .unwrap();
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .unwrap();
    let schema = schema_builder(db.clone()).finish();
    let sdl = schema.sdl();
    for (ty, root, table) in [
        ("Plain", "plain", "plain_rows"),
        ("Composed", "composed", "composed_rows"),
        ("Delegated", "delegated", "delegated_rows"),
    ] {
        graphql_orm::sqlx::query(&format!("INSERT INTO {table} (id, label, skipped, skip_true, output_only, output_explicit_read, hidden, explicit_read, skip_false, output_false, read_only) VALUES ('1','before','a','b','c','i','d','e','f','g','h')")).execute(db.pool()).await.unwrap();

        let object = block(&sdl, &format!("type {ty}"));
        let fields: Vec<_> = object
            .lines()
            .filter_map(|l| l.trim().split_once(':').map(|(name, _)| name))
            .collect();
        let mut expected = PUBLIC.to_vec();
        if ty == "Composed" {
            expected.push("uppercase");
        }
        assert_eq!(fields, expected, "{object}");
        let event = block(&sdl, &format!("type {ty}ChangedEvent"));
        assert_eq!(
            event,
            format!(
                "\taction: ChangeAction!\n\tchangeKind: ChangeKind!\n\tid: String!\n\tsourceEntity: String\n\tsourceId: String\n\tpath: [String!]!\n\t{root}: {ty}"
            )
        );
        let aggregate = block(&sdl, &format!("enum {ty}AggregateField"));
        assert_eq!(aggregate.lines().map(str::trim).collect::<Vec<_>>(), PUBLIC);
        for input in ["Create", "Update"] {
            let input = block(&sdl, &format!("input {input}{ty}Input"));
            for name in [
                "skipped",
                "skipTrue",
                "explicitRead",
                "readOnly",
                "skipFalse",
            ] {
                assert!(!input.contains(&format!("{name}:")), "{input}");
            }
            for name in ["outputOnly", "outputExplicitRead", "outputFalse", "hidden"] {
                assert!(input.contains(&format!("{name}:")), "{input}");
            }
        }
        assert!(block(&sdl, &format!("input {ty}OrderByInput")).contains("outputOnly:"));
        assert!(!block(&sdl, &format!("input {ty}KeysetOrderByInput")).contains("outputOnly:"));
        let page = schema
            .execute(format!(
                "{{ {root}sKeyset(page: {{limit: 1}}) {{ edges {{ cursor }} }} }}"
            ))
            .await;
        assert_eq!(
            page.errors[0]
                .extensions
                .as_ref()
                .unwrap()
                .get("code")
                .unwrap(),
            &graphql_orm::async_graphql::value!("FORBIDDEN")
        );

        for &name in HIDDEN.iter().chain(["RecordVersion"].iter()) {
            let message = format!("Unknown field \"{name}\" on type \"{ty}\"");
            for query in [
                format!("{{ {root}(id: \"1\") {{ {name} }} }}"),
                format!(
                    "mutation {{ update{ty}(id: \"1\", input: {{label: \"after\"}}) {{ {root} {{ {name} }} }} }}"
                ),
                format!("subscription {{ {root}Changed(key: \"1\") {{ {root} {{ {name} }} }} }}"),
            ] {
                let response = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    schema.execute_stream(query.clone()).next(),
                )
                .await
                .unwrap()
                .unwrap();
                assert!(
                    response
                        .errors
                        .iter()
                        .any(|error| error.message.starts_with(&message)),
                    "{query}: {:?}",
                    response.errors
                );
            }
        }
        let response = schema
            .execute(format!(
                "{{ {root}(id: \"1\") {{ label skipFalse outputFalse readOnly }} }}"
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(
            response.data.into_json().unwrap()[root],
            serde_json::json!({"label":"before","skipFalse":"f","outputFalse":"g","readOnly":"h"})
        );
    }
}
