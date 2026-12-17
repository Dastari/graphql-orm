use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Accounts",
    plural = "AccountViews",
    schema_policy = "external_read_only",
    read_policy = "accounts.read",
    mutations = false,
    subscriptions = true,
    changed_source = "companion",
    default_sort = "id ASC"
)]
pub struct AccountView {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "options",
    plural = "Options",
    schema_policy = "managed",
    read_policy = "options.read",
    write_policy = "options.write",
    default_sort = "id ASC"
)]
pub struct OptionItem {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
}

pub mod schema {
    use super::*;

    compose_schema_roots! {
        require_policies: true,
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "all",
                entities: [AccountView],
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
}

fn main() {
    let _ = schema::GRAPHQL_ORM_ROOT_SETS;
}
