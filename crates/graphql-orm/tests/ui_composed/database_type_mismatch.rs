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

pub mod schema {
    use super::*;

    graphql_orm::compose_schema_roots! {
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
                entities: [OptionItem],
            },
        },
    }
}

fn wrong_handles(
    sqlite_a: Database<SqliteBackend>,
    sqlite_b: Database<SqliteBackend>,
) {
    let _ = schema::try_schema_builder(schema::RootSetDatabases {
        erp: sqlite_a,
        cache: sqlite_b,
    });
}

fn main() {}
