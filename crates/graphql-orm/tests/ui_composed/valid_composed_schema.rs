use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Accounts",
    plural = "Accounts",
    schema_policy = "external_read_only",
    default_sort = "id ASC"
)]
pub struct Account {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "cache_freshness",
    plural = "CacheFreshnesses",
    schema_policy = "managed",
    default_sort = "id ASC"
)]
pub struct CacheFreshness {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
}

pub mod schema {
    use super::*;

    graphql_orm::compose_schema_roots! {
        auth: "required",
        max_page_limit: 200,
        client_metadata: true,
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
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [CacheFreshness],
                entities: [CacheFreshness],
            },
        },
    }
}

fn main() {
    let _ = schema::GRAPHQL_ORM_ROOT_SETS;
    let _ = schema::erp::graphql_orm_schema_snapshot("v1");
    let _ = schema::cache::graphql_orm_schema_target();
    let _ = schema::cache::graphql_orm_backup_entities();
}
