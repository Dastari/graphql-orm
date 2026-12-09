extern crate self as serde;

#[allow(dead_code, unused_macros)]
mod shadowed {
    use graphql_orm::prelude::*;

    struct Option;
    struct Vec;
    struct Box;
    struct Some;
    struct Ok;
    struct Err;
    struct Result;
    struct String;
    trait Into<T> {}
    mod std {}
    mod serde {}

    macro_rules! vec {
        ($($tt:tt)*) => {
            ::core::compile_error!("unqualified vec! macro used in generated code")
        };
    }

    macro_rules! format {
        ($($tt:tt)*) => {
            ::core::compile_error!("unqualified format! macro used in generated code")
        };
    }

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        Clone,
        Debug,
        ::graphql_orm::serde::Serialize,
        ::graphql_orm::serde::Deserialize,
    )]
    #[serde(crate = "::graphql_orm::serde")]
    #[graphql_entity(
        table = "items",
        backend = "sqlite",
        upsert = "id",
        lifetime(field = "expires_at", format = "unix_seconds")
    )]
    pub struct Item {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        id: ::std::string::String,
        #[filterable]
        #[graphql_orm(searchable(weight = "A"))]
        title: ::std::string::String,
        #[filterable(type = "int64")]
        expires_at: i64,
    }
}

fn main() {}
