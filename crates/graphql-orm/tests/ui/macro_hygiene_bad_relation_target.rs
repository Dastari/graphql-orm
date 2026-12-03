use graphql_orm::prelude::*;

#[derive(GraphQLRelations, Clone, Debug)]
#[graphql_entity(table = "records", backend = "sqlite")]
#[graphql(complex)]
struct Record {
    id: String,
    #[relation(target = "module::InvalidHere")]
    parent: Option<String>,
}

fn main() {}
