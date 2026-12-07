use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "mssql", table = "dbo.Accounts", plural = "Accounts", schema_policy = "external_read_only")]
pub struct Account {
    #[primary_key]
    #[sortable]
    pub id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "external_options", plural = "ExternalOptions", schema_policy = "external_read_only")]
pub struct ExternalOption {
    #[primary_key]
    #[sortable]
    pub id: String,
}

compose_schema_roots! {
    root_sets: {
        erp: {
            backend: "mssql",
            schema_policy: "external_read_only",
            generated_mutations: "none",
            generated_subscriptions: "none",
            entities: [Account],
        },
        cache: {
            backend: "sqlite",
            schema_policy: "managed",
            generated_mutations: "none",
            generated_subscriptions: "none",
            entities: [ExternalOption],
        },
    },
}

fn main() {}
