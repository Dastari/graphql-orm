use graphql_orm::prelude::*;

#[derive(GraphQLSchemaEntity, Clone, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.SchemaOnlyItems",
    plural = "SchemaOnlyItems",
    schema_policy = "external_writable"
)]
struct SchemaOnlyIdentityItem {
    #[primary_key]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

fn main() {}
