use graphql_orm::prelude::*;

#[derive(async_graphql::InputObject)]
struct AuditNote {
    reason: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "audited_records",
    plural = "AuditedRecords",
    mutation_shapes = "create,update,delete",
    delete_expected_version = "required",
    transient_input(type = "AuditNote", on = "create,update,delete", name = "audit"),
)]
struct AuditedRecord {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "all_ops_records",
    plural = "AllOpsRecords",
    upsert = "code",
    transient_input(
        type = "String",
        on = "create, update, delete, upsert",
        name = "reason",
        required = false
    ),
)]
struct AllOpsRecord {
    #[primary_key]
    #[sortable]
    id: String,
    #[unique]
    code: String,
    title: String,
}

fn main() {
    let _ = std::marker::PhantomData::<(AuditedRecord, AllOpsRecord)>;
}
