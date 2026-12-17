use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.MutationShapeUpsertItems",
    plural = "MutationShapeUpsertItems",
    schema_policy = "external_writable",
    mutation_shapes = "upsert"
)]
struct MutationShapeUpsertIdentityItem {
    #[primary_key]
    #[sortable]
    #[graphql_orm(auto_generated = "mssql_identity")]
    id: i32,
    label: String,
}

fn main() {}
