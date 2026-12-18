use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "targets", plural = "Targets")]
struct Target {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i32,
    #[graphql_orm(private)]
    secret_tier: i32,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "sources", plural = "Sources")]
#[graphql(rename_fields = "camelCase")]
struct Source {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i32,
    target_id: i32,
    #[graphql(skip)]
    #[graphql_orm(read = false)]
    #[relation(
        target = "Target",
        from = "target_id",
        to = "id",
        target_condition(column = "secret_tier", equals = 1),
        propagate_change = "up",
        emit_fk = false
    )]
    target: Option<Target>,
}

fn main() {}
