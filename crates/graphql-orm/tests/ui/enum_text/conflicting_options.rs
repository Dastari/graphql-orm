use graphql_orm::prelude::*;

#[derive(
    graphql_orm::async_graphql::Enum,
    Copy,
    Clone,
    Debug,
    Eq,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
)]
enum Stage {
    Open,
    Done,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct Json {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text, json)]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct SpatialField {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text, spatial(geometry_type = "Point", srid = 4326))]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct ReadTransform {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text)]
    #[transform(read = "decrypt")]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct Key {
    id: String,
    #[primary_key]
    #[graphql_orm(enum_text)]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct TextFilter {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text)]
    #[filterable(type = "string")]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct Search {
    #[primary_key]
    id: String,
    #[graphql_orm(enum_text, searchable(weight = "A"))]
    stage: Stage,
}

#[derive(RepositoryEntity, Clone, Debug)]
#[repository_entity(table = "tickets", backend = "sqlite")]
struct FilterWithoutOption {
    #[primary_key]
    id: String,
    #[filterable(type = "enum")]
    stage: Stage,
}

fn main() {}
