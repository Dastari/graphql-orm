use graphql_orm::prelude::*;

#[derive(GraphQLSchemaEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "targets", plural = "Targets")]
struct Target {
    #[primary_key]
    #[sortable]
    id: i32,
    binding: String,
    #[graphql_orm(db_column = "__gom_relation_ordinal")]
    reserved_col: i32,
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
        internal_key(from = "binding", to = "binding", side = "source"),
        emit_fk = false
    )]
    target: Option<Target>,
}

fn main() {}
