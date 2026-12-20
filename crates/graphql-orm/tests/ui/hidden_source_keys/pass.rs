use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "targets", plural = "Targets")]
struct Target {
    #[primary_key]
    #[sortable]
    id: i32,
    #[graphql_orm(read_policy = "audience")]
    tenant: String,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "sources", plural = "Sources")]
struct Source {
    #[primary_key]
    #[sortable]
    id: i32,
    target_id: i32,
    #[graphql(skip)]
    #[graphql_orm(read = false, subscribe = false, filter = "repository")]
    #[filterable(type = "string")]
    partition: String,
    #[graphql(skip)]
    #[graphql_orm(read = false)]
    #[relation(target = "Target", from = ["target_id", "partition"], to = ["id", "tenant"],
        propagate_change = "up", emit_fk = false,
        hidden_source_key(from = "partition", to = "tenant"))]
    target: Option<Target>,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "nodes", plural = "Nodes")]
struct Node {
    #[primary_key]
    #[sortable]
    id: i32,
    #[graphql(skip)]
    #[graphql_orm(read = false, subscribe = false)]
    link: i32,
    #[graphql(skip)]
    #[graphql_orm(read = false)]
    #[relation(target = "Self", from = "link", to = "id",
        propagate_change = "up", emit_fk = false,
        hidden_source_key(from = "link", to = "id"))]
    parent: Option<Box<Node>>,
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "pairs", plural = "Pairs")]
struct Pair {
    #[primary_key]
    #[sortable]
    id: i32,
    #[graphql(skip)]
    #[graphql_orm(read = false, subscribe = false)]
    owner: i32,
    #[graphql(skip)]
    #[graphql_orm(read = false, subscribe = false)]
    partition: String,
    #[graphql(skip)]
    #[graphql_orm(read = false)]
    #[relation(target = "Target", from = ["owner", "partition"], to = ["id", "tenant"],
        propagate_change = "up", emit_fk = false,
        hidden_source_key(from = "partition", to = "tenant"),
        hidden_source_key(from = "owner", to = "id"))]
    target: Option<Target>,
}

fn main() {}
