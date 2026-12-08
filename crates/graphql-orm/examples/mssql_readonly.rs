#[cfg(feature = "_mssql")]
use graphql_orm::prelude::*;

#[cfg(feature = "_mssql")]
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Jobs",
    plural = "Jobs",
    default_sort = "[JobId] ASC"
)]
pub struct LegacyJob {
    #[primary_key]
    #[graphql_orm(db_column = "JobId", write = false)]
    #[filterable(type = "number")]
    #[sortable]
    pub id: i64,

    #[graphql_orm(db_column = "JobName", write = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub job_name: String,

    #[graphql_orm(db_column = "IsClosed", write = false)]
    #[filterable(type = "boolean")]
    pub closed: bool,

    #[graphql_orm(db_column = "StartedAt", write = false)]
    #[filterable(type = "date")]
    #[sortable]
    pub started_at: Option<String>,
}

#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_read_only",
    query_custom_ops: [],
    entities: [LegacyJob],
}

#[cfg(feature = "_mssql")]
pub fn build_schema(pool: graphql_orm::db::mssql::MssqlPool) -> AppSchema {
    let database = graphql_orm::db::Database::<MssqlBackend>::new(pool);
    schema_builder(database)
        .data(graphql_orm::graphql::auth::AuthSubject::new(
            "mssql-readonly-example",
        ))
        .finish()
}

fn main() {}
