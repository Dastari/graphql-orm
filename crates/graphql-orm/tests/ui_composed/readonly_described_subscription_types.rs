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
pub struct DescribedSub;

#[graphql_orm_custom_operations(kind = "subscription", authorization = false)]
#[graphql_orm::async_graphql::Subscription]
impl DescribedSub {
    /// Emits a heartbeat tick.
    async fn ticks(&self) -> impl graphql_orm::futures::Stream<Item = i32> {
        graphql_orm::futures::stream::empty()
    }
}

compose_schema_roots! {
    root_sets: {
        erp: {
            backend: "mssql",
            schema_policy: "external_read_only",
            generated_mutations: "none",
            generated_subscriptions: "none",
            described_subscription_types: [DescribedSub],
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
