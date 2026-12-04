use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "nodes", plural = "Nodes")]
struct Node {
    #[primary_key]
    #[sortable]
    id: i32,
    parent_id: Option<i32>,
    binding: String,
    #[relation(
        target = "Node",
        from = ["parent_id", "binding"],
        to = ["id", "binding"],
        internal_key(from = "binding", to = "binding", side = "target"),
        emit_fk = false
    )]
    parent: Option<Box<Node>>,
}

fn main() {}
