use graphql_orm::prelude::*;

#[backend_selected_graphql_entity(
    mssql_feature = " ",
    table = "invalid_feature_records",
    plural = "InvalidFeatureRecords"
)]
#[derive(GraphQLEntity, Clone, Debug)]
struct InvalidFeatureRecord {
    #[primary_key]
    pub id: String,
}

fn main() {}
