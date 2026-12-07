use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "mssql", table = "dbo.Accounts", plural = "Accounts", schema_policy = "external_read_only")]
pub struct Account {
    #[primary_key]
    #[sortable]
    pub id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "options", plural = "Options", schema_policy = "managed")]
pub struct OptionItem {
    #[primary_key]
    #[sortable]
    pub id: String,
}

#[derive(Default)]
pub struct ExtraMutation;

#[graphql_orm_root_fields]
#[graphql_orm::async_graphql::Object]
impl ExtraMutation {
    async fn ping(&self) -> bool {
        true
    }
}

compose_schema_roots! {
    root_sets: {
        erp: {
            backend: "mssql",
            schema_policy: "external_read_only",
            generated_mutations: "none",
            generated_subscriptions: "none",
            extra_mutation_types: [ExtraMutation],
            entities: [Account],
        },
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
