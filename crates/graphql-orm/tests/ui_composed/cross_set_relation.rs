use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "options", plural = "Options", schema_policy = "managed")]
pub struct OptionItem {
    #[primary_key]
    #[sortable]
    pub id: String,
}

#[derive(
    graphql_orm::async_graphql::SimpleObject,
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(backend = "mssql", table = "dbo.SalesOrders", plural = "SalesOrders", schema_policy = "external_read_only")]
pub struct SalesOrder {
    #[primary_key]
    #[sortable]
    pub id: String,
    pub option_id: String,
    #[relation(target = "OptionItem", from = "option_id", to = "id")]
    #[graphql(skip)]
    pub option: Option<OptionItem>,
}

compose_schema_roots! {
    root_sets: {
        erp: {
            backend: "mssql",
            schema_policy: "external_read_only",
            generated_mutations: "none",
            generated_subscriptions: "none",
            entities: [SalesOrder],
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
