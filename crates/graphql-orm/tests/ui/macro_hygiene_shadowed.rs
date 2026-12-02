// Shadow the external-prelude name too. Generated derives must route Serde
// through graphql_orm even when the application never imports Serde directly.
extern crate self as serde;

#[allow(dead_code)]
mod shadowed {
    use graphql_orm::prelude::*;

    struct Option;
    struct Vec;
    struct Box;
    struct Some;
    struct Ok;
    struct Err;
    struct Result;
    mod std {}
    mod serde {}

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug,
        ::graphql_orm::serde::Serialize, ::graphql_orm::serde::Deserialize,
    )]
    #[serde(crate = "::graphql_orm::serde")]
    #[graphql_entity(table = "records", backend = "sqlite", upsert = "id")]
    pub struct Record {
        #[primary_key]
    #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: String,
        #[filterable]
        title: String,
    }
}

fn main() {}
