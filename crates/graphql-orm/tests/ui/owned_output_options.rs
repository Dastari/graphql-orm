use graphql_orm::prelude::*;

#[derive(GraphQLEntity)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
#[graphql(rename_fields = "camelCase", guard = "Guard", visible = true)]
#[graphql(inaccessible, flatten, requires_scopes = "records.read")]
struct Record {
    #[primary_key]
    id: String,
    #[graphql(name = "value", visible = false, guard = "Guard")]
    #[graphql(flatten, inaccessible, requires_scopes = "records.read")]
    value: String,
}

#[derive(GraphQLEntity)]
#[graphql_entity(backend = "sqlite", table = "items", plural = "Items")]
#[graphql_orm(object_fields)]
#[graphql(guard = "Guard", visible = "is_visible", inaccessible, flatten)]
#[graphql(requires_scopes = "items.read")]
struct Item {
    #[primary_key]
    id: String,
    #[graphql(guard = "Guard", visible = true, inaccessible = false, flatten = false)]
    #[graphql(requires_scopes = "items.read")]
    value: String,
}

fn main() {}
