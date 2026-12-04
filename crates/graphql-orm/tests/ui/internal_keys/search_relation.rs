use graphql_orm::prelude::*;

#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "targets", plural = "Targets")]
struct Target {
    #[primary_key]
    #[sortable]
    id: i32,
    name: String,
    binding: String,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "sources", plural = "Sources")]
#[graphql_orm(search(index = true))]
struct Source {
    #[primary_key]
    #[sortable]
    id: i32,
    target_id: i32,
    #[graphql_orm(private)]
    binding: String,
    #[graphql_orm(search_relation(fields = ["name"], weight = "C"))]
    #[relation(
        target = "Target",
        from = ["target_id", "binding"],
        to = ["id", "binding"],
        internal_key(from = "binding", to = "binding", side = "source"),
        emit_fk = false
    )]
    target: Option<Target>,
}

fn main() {}
