use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records")]
struct Record {
    #[primary_key]
    #[sortable]
    id: String,
}

schema_roots! {
    generated_subscriptions: "allowlist",
    generated_subscription_allowlist: [Record, Record],
    entities: [Record],
}

fn main() {}
