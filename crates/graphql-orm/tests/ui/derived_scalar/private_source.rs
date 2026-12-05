use graphql_orm::prelude::*;

#[derive(graphql_orm::async_graphql::Enum, Copy, Clone, Debug, Eq, PartialEq)]
enum WindowState {
    Cancelled,
    Open,
}

#[derive(GraphQLEntity)]
#[graphql_entity(table = "windows", backend = "sqlite")]
#[graphql_orm(derived_scalar(
    name = "state",
    enum_type = "WindowState",
    expression = "CASE WHEN cancelled_at IS NOT NULL THEN Cancelled ELSE Open END",
))]
struct Window {
    #[primary_key]
    id: String,
    #[graphql_orm(private)]
    cancelled_at: Option<i64>,
}

fn main() {}
