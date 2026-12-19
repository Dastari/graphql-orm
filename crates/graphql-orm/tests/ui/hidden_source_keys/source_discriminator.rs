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
    #[transform(read = "lowercase")]
    kind: String,
    #[graphql(skip)]
    #[graphql_orm(read = false, subscribe = false, filter = "repository")]
    #[filterable(type = "string")]
    partition: String,
    #[graphql(skip)]
    #[graphql_orm(read = false)]
    #[relation(target = "Target", from = ["target_id", "partition"], to = ["id", "tenant"],
        source_condition(field = "kind", equals = "a"),
        propagate_change = "up", emit_fk = false,
        hidden_source_key(from = "partition", to = "tenant"))]
    target: Option<Target>,
}

fn lowercase(value: String) -> String {
    value.to_lowercase()
}

fn main() {
    assert_eq!(lowercase("A".into()), "a");
}
