use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "items_a", plural = "ItemsA", schema_policy = "managed")]
pub struct ItemA {
    #[primary_key]
    #[sortable]
    pub id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "items_b", plural = "ItemsB", schema_policy = "managed")]
pub struct ItemB {
    #[primary_key]
    #[sortable]
    pub id: String,
}

compose_schema_roots! {
    root_sets: {
        first: {
            backend: "sqlite",
            source_label: "shared",
            schema_policy: "managed",
            generated_mutations: "none",
            generated_subscriptions: "none",
            entities: [ItemA],
        },
        second: {
            backend: "sqlite",
            source_label: "shared",
            schema_policy: "managed",
            generated_mutations: "none",
            generated_subscriptions: "none",
            entities: [ItemB],
        },
    },
}

fn main() {}
