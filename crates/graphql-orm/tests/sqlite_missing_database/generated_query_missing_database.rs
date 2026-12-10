#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::graphql::input_validation::GeneratedInputValidation;
use graphql_orm::graphql::subscriptions::GeneratedSubscriptionAdmission;
use graphql_orm::prelude::*;

const LOADER_ERROR: &str =
    "graphql-orm Federation loader not registered; build the schema with schema_builder(database)";

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "missing_database_records",
    plural = "MissingDatabaseRecords",
    auth = "none",
    aggregate = true,
    keyset = "id asc",
    federation_key(fields = ["id"]),
    node_id
)]
struct MissingDatabaseRecord {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(searchable(weight = "A"))]
    title: String,
}

async fn assert_missing_database(field: &str) {
    let schema = async_graphql::Schema::build(
        MissingDatabaseRecordQueries,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .extension(GeneratedInputValidation)
    .finish();

    let response = schema.execute(format!("{{ {field} }}")).await;
    assert_eq!(response.errors.len(), 1, "{field}: {response:?}");
    let error = &response.errors[0];
    super::assert_sanitized_database_error(error);
    assert_eq!(error.path.len(), 1, "{field}: {error:?}");
}

#[tokio::test]
async fn point_read_returns_a_missing_database_error() {
    assert_missing_database(r#"missingDatabaseRecord(id: "a") { id }"#).await;
}

#[tokio::test]
async fn list_returns_a_missing_database_error() {
    assert_missing_database("missingDatabaseRecords { edges { cursor } }").await;
}

#[tokio::test]
async fn keyset_and_scan_return_missing_database_errors() {
    assert_missing_database("missingDatabaseRecordsKeyset(page: {limit: 1}) { edges { cursor } }")
        .await;
    assert_missing_database("missingDatabaseRecordsScan(page: {limit: 1}) { pageInfo { status } }")
        .await;
}

#[tokio::test]
async fn search_returns_a_missing_database_error() {
    assert_missing_database(
        r#"missingDatabaseRecordsSearch(search: {query: "a"}) { edges { cursor } }"#,
    )
    .await;
}

#[tokio::test]
async fn aggregate_returns_a_missing_database_error() {
    assert_missing_database("missingDatabaseRecordsAggregate(groupBy: [], metrics: [{operator: COUNT}], groupLimit: 1) { metrics { value } }").await;
}

#[tokio::test]
async fn federation_reads_report_missing_database_and_loader() {
    let id = graphql_orm::graphql::federation::encode_node_id(
        "MissingDatabaseRecord",
        vec![serde_json::json!("a")],
    );
    let queries = [
        r#"{ _entities(representations: [{__typename: "MissingDatabaseRecord", id: "a"}]) { ... on MissingDatabaseRecord { id } } }"#.to_owned(),
        format!(r#"{{ _entities(representations: [{{__typename: "MissingDatabaseRecord", NodeId: "{}"}}]) {{ ... on MissingDatabaseRecord {{ id }} }} }}"#, id.0),
    ];
    for register_database in [false, true] {
        let mut builder = async_graphql::Schema::build(
            MissingDatabaseRecordQueries,
            async_graphql::EmptyMutation,
            async_graphql::EmptySubscription,
        )
        .enable_federation();
        if register_database {
            builder = builder.data(Database::connect_sqlite("sqlite::memory:").await.unwrap());
        }
        let schema = builder.finish();
        for query in &queries {
            let response = schema.execute(query).await;
            assert_eq!(response.errors.len(), 1, "{query}: {response:?}");
            if register_database {
                assert_eq!(
                    response.errors[0].message, LOADER_ERROR,
                    "{query}: {response:?}"
                );
            } else {
                super::assert_sanitized_database_error(&response.errors[0]);
            }
        }
    }
}

#[tokio::test]
async fn changed_subscription_uses_the_same_sanitized_database_error() {
    use graphql_orm::futures::StreamExt;

    let schema = async_graphql::Schema::build(
        MissingDatabaseRecordQueries,
        async_graphql::EmptyMutation,
        MissingDatabaseRecordSubscriptions,
    )
    .extension(GeneratedInputValidation)
    .extension(GeneratedSubscriptionAdmission(vec![
        MissingDatabaseRecord::__GOM_CHANGED_ROOT_NAME,
    ]))
    .finish();
    let mut stream =
        schema.execute_stream("subscription { missingDatabaseRecordChanged { action } }");
    let response = stream.next().await.expect("missing database response");
    assert_eq!(response.errors.len(), 1, "{response:?}");
    super::assert_sanitized_database_error(&response.errors[0]);
}

struct DirectRecordQuery;

#[async_graphql::Object]
impl DirectRecordQuery {
    async fn record(&self) -> MissingDatabaseRecord {
        MissingDatabaseRecord {
            id: "a".into(),
            title: "Record".into(),
        }
    }
}

#[tokio::test]
async fn node_id_object_field_reports_the_sanitized_database_error() {
    let schema = async_graphql::Schema::build(
        DirectRecordQuery,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .finish();
    let response = schema.execute("{ record { NodeId } }").await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    super::assert_sanitized_database_error(&response.errors[0]);
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "missing_db_children", auth = "none")]
struct MissingDbChild {
    #[primary_key]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    parent_id: String,
    #[filterable(type = "string")]
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "missing_db_parents", auth = "none")]
struct MissingDbParent {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql(skip)]
    #[relation(
        target = "MissingDbChild",
        from = "id",
        to = "parent_id",
        multiple,
        filter,
        order_aggregate(name = "childCount", aggregate = "count")
    )]
    children: Vec<MissingDbChild>,
}

struct DirectRelationPrepareQuery;

#[async_graphql::Object]
impl DirectRelationPrepareQuery {
    async fn prepare_relation_filter(
        &self,
        ctx: &async_graphql::Context<'_>,
        mut filter: MissingDbParentWhereInput,
    ) -> async_graphql::Result<bool> {
        let mut budget = graphql_orm::graphql::orm::RelationFilterBudget::new();
        filter.__gom_prepare_read(ctx, 0, &mut budget).await?;
        Ok(true)
    }

    async fn prepare_relation_order(
        &self,
        ctx: &async_graphql::Context<'_>,
        mut order: MissingDbParentOrderByInput,
    ) -> async_graphql::Result<bool> {
        let mut budget = graphql_orm::graphql::orm::RelationFilterBudget::new();
        order.__gom_prepare_read(ctx, &mut budget).await?;
        Ok(true)
    }
}

#[tokio::test]
async fn relation_filter_prepare_reports_the_sanitized_database_error() {
    let schema = async_graphql::Schema::build(
        DirectRelationPrepareQuery,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .finish();
    let response = schema
        .execute(r#"{ prepareRelationFilter(filter: { children: [{ label: { eq: "a" } }] }) }"#)
        .await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    super::assert_sanitized_database_error(&response.errors[0]);
}

#[tokio::test]
async fn relation_order_prepare_reports_the_sanitized_database_error() {
    let schema = async_graphql::Schema::build(
        DirectRelationPrepareQuery,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .finish();
    let response = schema
        .execute(r#"{ prepareRelationOrder(order: { childCount: ASC }) }"#)
        .await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    super::assert_sanitized_database_error(&response.errors[0]);
}
