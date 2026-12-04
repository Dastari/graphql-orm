use graphql_orm::prelude::*;

#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "targets", plural = "Targets")]
struct Target {
    #[primary_key]
    #[sortable]
    id: i32,
    source_id: i32,
    binding: String,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "sources", plural = "Sources")]
struct Source {
    #[primary_key]
    #[sortable]
    id: i32,
    #[graphql_orm(private)]
    binding: String,
    #[relation(
        target = "Target",
        from = ["id", "binding"],
        to = ["source_id", "binding"],
        internal_key(from = "binding", to = "binding", side = "source"),
        multiple,
        order_aggregate(name = "TargetCount", aggregate = "count"),
        emit_fk = false
    )]
    targets: Vec<Target>,
}

fn main() {}
