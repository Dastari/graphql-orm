use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "del_invalid_val",
    plural = "DelInvalidVals",
    delete_expected_version = "optional",
)]
struct DelInvalidVal {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "del_no_version",
    plural = "DelNoVersions",
    mutation_shapes = "create,update,delete",
    delete_expected_version = "required",
)]
struct DelNoVersion {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "del_with_many",
    plural = "DelWithManys",
    delete_expected_version = "required",
)]
struct DelWithMany {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "del_no_delete_shape",
    plural = "DelNoDeleteShapes",
    mutation_shapes = "create,update",
    delete_expected_version = "required",
)]
struct DelNoDeleteShape {
    #[primary_key]
    #[sortable]
    id: String,
    title: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "del_parents", plural = "DelParents")]
struct DelParent {
    #[primary_key]
    #[sortable]
    id: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "del_cascade_child",
    plural = "DelCascadeChildren",
    mutation_shapes = "create,update,delete",
    delete_expected_version = "required",
)]
struct DelCascadeChild {
    #[primary_key]
    #[sortable]
    id: String,
    parent_id: String,
    #[relation(target = "DelParent", from = "parent_id", to = "id", on_delete = "cascade")]
    #[graphql(skip)]
    #[serde(skip)]
    parent: (),
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}

fn main() {}
