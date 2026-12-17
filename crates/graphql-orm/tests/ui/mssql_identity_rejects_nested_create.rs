use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.NestedChildItems",
    plural = "NestedChildItems",
    schema_policy = "external_writable",
    nested_create_keys = "parent_id",
    auth = "none"
)]
struct NestedChildIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    parent_id: i32,
    label: String,
}

fn main() {}
