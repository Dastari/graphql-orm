use graphql_orm::prelude::*;

#[derive(GraphQLEntity, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(table = "labels", backend = "mssql")]
struct MssqlLabel {
    #[primary_key]
    #[sortable]
    pub id: String,
    pub record_id: String,
    pub label: String,
}

#[derive(
    GraphQLEntity,
    graphql_orm::async_graphql::SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
)]
#[graphql(complex)]
#[graphql_entity(table = "articles", backend = "mssql")]
struct MssqlSearchRelationField {
    #[primary_key]
    #[sortable]
    pub id: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "MssqlLabel", from = "id", to = "record_id", multiple, emit_fk = false)]
    pub labels: Vec<MssqlLabel>,
}

#[graphql_orm::async_graphql::ComplexObject]
impl MssqlSearchRelationField {}

fn main() {}
