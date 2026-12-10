use graphql_orm::prelude::*;

#[backend_selected_graphql_entity(
    mssql_feature = "_mssql",
    mssql_feature = "mssql",
    table = "duplicate_feature_records",
    plural = "DuplicateFeatureRecords"
)]
#[derive(GraphQLEntity, Clone, Debug)]
struct DuplicateFeatureRecord {
    #[primary_key]
    pub id: String,
}

fn main() {}
