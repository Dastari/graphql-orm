//! Host items with shadowed prelude and helper names compile cleanly with
//! `#[graphql_entity(dependent_deletes)]`, and dependent-delete write-pipeline
//! helpers do not leak into wildcard `prelude::*` exports (#724).
#![allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports
)]

mod host {
    pub struct GeneratedDependentWrite;
    pub struct GeneratedDependentDeleteOutcome;
    pub fn __run_generated_dependent_delete() {}
    pub fn __run_generated_dependent_delete_with_transient() {}
    pub fn __select_dependent_rows() {}
    pub fn __prepare_dependent_write() {}
}

use graphql_orm::prelude::*;
use host::*;

struct Result;
struct Option;
struct Vec;
struct Box;
struct HashSet;
struct Input;
struct __GOM_HAS_NOTIFY;
struct __GOM_UPDATE_TRANSIENT_ARGUMENT;
struct __GOM_DEPENDENT_UPDATE_FIELDS;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "hygiene_dep_parents",
    plural = "HygieneDepParents",
    dependent_deletes,
    notify_with = "Self::on_committed",
    default_sort = "id ASC"
)]
pub struct HygieneDepParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: std::string::String,
    name: std::string::String,
}

impl HygieneDepParentMutations {
    async fn on_committed(
        _ctx: &graphql_orm::async_graphql::Context<'_>,
        _pool: &graphql_orm::DbPool,
        _entity: &HygieneDepParent,
        _action: ChangeAction,
    ) -> graphql_orm::async_graphql::Result<()> {
        std::result::Result::Ok(())
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "hygiene_dep_children",
    plural = "HygieneDepChildren",
    dependent_deletes,
    default_sort = "id ASC"
)]
pub struct HygieneDepChild {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: std::string::String,
    parent_id: std::option::Option<std::string::String>,
    #[relation(
        target = "HygieneDepParent",
        from = "parent_id",
        to = "id",
        on_delete = "set_null"
    )]
    parent: std::option::Option<HygieneDepParent>,
}

fn main() {}
