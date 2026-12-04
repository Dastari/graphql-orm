use graphql_orm::prelude::*;

#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "targets", plural = "Targets")]
struct Target {
    #[primary_key]
    #[sortable]
    id: i32,
    #[graphql(skip)]
    #[graphql_orm(private)]
    binding: String,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "sources", plural = "Sources")]
struct Source {
    #[primary_key]
    #[sortable]
    id: i32,
    target_id: i32,
    #[graphql_orm(private)]
    binding: String,
    #[relation(
        target = "Target",
        from = ["target_id", "binding"],
        to = ["id", "binding"],
        server_only_key(from = "binding", to = "binding"),
        internal_key(from = "binding", to = "binding", side = "both"),
        emit_fk = false
    )]
    target: Option<Target>,
}

fn main() {}
