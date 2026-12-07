//! Host items with the names generated nested create introduces, plus a check
//! that nested-create pipeline helpers stay out of wildcard prelude / orm glob
//! exports.
#![allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports
)]

mod host {
    pub struct GeneratedNestedCreateParent;
    pub struct GeneratedNestedCreateChild;
    pub struct GeneratedNestedCreateState;
    pub struct NestedCreatePrepareContext;
    pub struct NestedCreateWriteContext;
    pub struct PreparedNestedCreateGroup;
    pub fn __run_generated_nested_create() {}
    pub fn __run_generated_nested_create_with_transient() {}
}

use graphql_orm::prelude::*;
use host::*;

const __gom_tx: () = ();
const __gom_key: () = ();
const __gom_input: () = ();
const __gom_child_count: () = ();
const __gom_prepare: () = ();
const __gom_children: () = ();
const __gom_prepared: () = ();
const __gom_binding: () = ();
const __gom_nested: () = ();
const __gom_children_0: () = ();
const __gom_children_1: () = ();
const __gom_prepared_0: () = ();
const __gom_prepared_1: () = ();

struct __GomHygieneParentNestedCreateAdapter;
struct __GomHygieneTransientParentNestedCreateAdapter;

struct Row;
struct GraphqlInput;
struct Input;
struct Key;
struct ExtractedChildren;
struct PreparedChildren;
struct NestedInput;
struct CreateInput;
struct Binding;
struct __GOM_INSERT_SQL;
struct __GOM_CREATE_MUTATION_FIELDS;
struct __GOM_INPUT_ARG_NAME;
struct __GOM_TRANSIENT_ARGUMENT;
struct __GOM_NESTED_CREATE_TABLE;
struct __GOM_CREATE_MUTATION_NAME;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "hygiene_nested_lines",
    plural = "HygieneNestedLines",
    nested_create_keys = ["parent_id", "tenant"]
)]
pub struct HygieneNestedLine {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    parent_id: String,
    tenant: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "hygiene_nested_tags",
    plural = "HygieneNestedTags",
    nested_create_keys = ["parent_id"]
)]
pub struct HygieneNestedTag {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    parent_id: String,
    name: String,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    graphql_orm::async_graphql::SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "hygiene_nested_parents",
    plural = "HygieneNestedParents"
)]
#[graphql(complex)]
pub struct HygieneParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    tenant: String,
    #[relation(
        target = "HygieneNestedLine",
        from = ["id", "tenant"],
        to = ["parent_id", "tenant"],
        multiple,
        nested_create,
        emit_fk = false
    )]
    #[graphql(skip)]
    #[serde(default)]
    lines: Vec<HygieneNestedLine>,
    #[relation(
        target = "HygieneNestedTag",
        from = ["id"],
        to = ["parent_id"],
        multiple,
        nested_create,
        emit_fk = false
    )]
    #[graphql(skip)]
    #[serde(default)]
    tags: Vec<HygieneNestedTag>,
}

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    graphql_orm::async_graphql::SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(
    backend = "sqlite",
    table = "hygiene_nested_transient_parents",
    plural = "HygieneNestedTransientParents",
    transient_input(type = "String", on = "create", name = "auditReason")
)]
#[graphql(complex)]
pub struct HygieneTransientParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    tenant: String,
    #[relation(
        target = "HygieneNestedLine",
        from = ["id", "tenant"],
        to = ["parent_id", "tenant"],
        multiple,
        nested_create,
        emit_fk = false
    )]
    #[graphql(skip)]
    #[serde(default)]
    lines: Vec<HygieneNestedLine>,
}

fn require_host_names() {
    let _: GeneratedNestedCreateParent;
    let _: GeneratedNestedCreateChild;
    let _: GeneratedNestedCreateState;
    let _: NestedCreatePrepareContext;
    let _: NestedCreateWriteContext;
    let _: PreparedNestedCreateGroup;
    __run_generated_nested_create();
    __run_generated_nested_create_with_transient();
}

mod orm_glob {
    use super::host::*;
    use graphql_orm::graphql::orm::*;

    fn require_host_names() {
        let _: GeneratedNestedCreateParent;
        let _: GeneratedNestedCreateChild;
        let _: GeneratedNestedCreateState;
        let _: NestedCreatePrepareContext;
        let _: NestedCreateWriteContext;
        let _: PreparedNestedCreateGroup;
        __run_generated_nested_create();
        __run_generated_nested_create_with_transient();
    }
}

fn main() {
    require_host_names();
}
