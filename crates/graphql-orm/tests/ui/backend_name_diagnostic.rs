use graphql_orm::prelude::{
    GraphQLEntity, GraphQLOperations, GraphQLRelations, RepositoryEntity, graphql_policy_object,
    schema_roots,
};

#[derive(GraphQLEntity)]
#[graphql_entity(table = "records", backend = "sqlite3")]
struct Record {
    #[primary_key]
    id: String,
}

#[derive(GraphQLOperations)]
#[graphql_entity(table = "entries", backend = "sqlite3")]
struct Entry {
    #[primary_key]
    id: String,
}

#[derive(GraphQLRelations)]
#[graphql_entity(table = "items", backend = "sqlite3")]
struct Item {
    id: String,
}

#[derive(RepositoryEntity)]
#[repository_entity(table = "notes", backend = "sqlite3")]
struct Note {
    #[primary_key]
    id: String,
}

#[graphql_policy_object]
#[derive(graphql_orm::async_graphql::SimpleObject, GraphQLEntity)]
#[graphql(complex)]
#[graphql_entity(table = "messages", backend = "sqlite3")]
struct Message {
    #[primary_key]
    id: String,
}

schema_roots!(backend: "sqlite3", entities: []);

fn main() {}
