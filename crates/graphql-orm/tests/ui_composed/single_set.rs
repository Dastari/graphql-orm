use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "options", plural = "Options", schema_policy = "managed")]
pub struct OptionItem {
    #[primary_key]
    #[sortable]
    pub id: String,
}

compose_schema_roots! {
    root_sets: {
        cache: {
            backend: "sqlite",
            schema_policy: "managed",
            generated_mutations: "none",
            generated_subscriptions: "none",
            entities: [OptionItem],
        },
    },
}

fn main() {}
