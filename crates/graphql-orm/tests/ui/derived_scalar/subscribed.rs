use graphql_orm::prelude::*;

#[derive(graphql_orm::async_graphql::Enum, Copy, Clone, Debug, Eq, PartialEq)]
enum WindowState {
    Expired,
    Open,
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "windows", backend = "sqlite")]
#[graphql_orm(derived_scalar(
    name = "state",
    enum_type = "WindowState",
    subscribe = true,
    expression = "CASE WHEN expires_at <= :now THEN Expired ELSE Open END",
))]
struct Window {
    #[primary_key]
    id: String,
    expires_at: i64,
}

fn main() {}
