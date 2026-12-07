use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records", subscriptions = false)]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
}

schema_roots! {
    generated_subscriptions: "allowlist",
    generated_subscription_allowlist: [Record],
    entities: [Record],
}

fn main() {}
