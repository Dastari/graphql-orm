//! Unsupported `#[serde(rename(...))]` forms on `#[graphql_orm(sensitive)]`
//! fields must fail closed at derive time rather than skipping JSON redaction.
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "bad_serde_rename",
    plural = "BadSerdeRenames",
    default_sort = "id ASC"
)]
struct BadSerdeRename {
    #[primary_key]
    id: String,
    #[graphql_orm(sensitive)]
    #[serde(rename(unsupported = "wire_secret"))]
    secret_token: String,
}

fn main() {}
