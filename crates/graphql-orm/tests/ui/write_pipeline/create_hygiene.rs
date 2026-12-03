//! Host items with the names standalone create generation introduces.
//! Single-key and composite-key entities both derive in this module.
#![allow(dead_code, non_camel_case_types, non_upper_case_globals)]

use graphql_orm::prelude::*;

const __gom_create_state: () = ();
const __gom_key: () = ();
const __gom_tx: () = ();
const __gom_key_values: () = ();
const __gom_hook_id: () = ();
const __gom_row_key: () = ();

struct __GomAuditRecordCreateAdapter;
struct __GomCompositeAuditRecordCreateAdapter;

// Trait members and runtime paths also appear in the generated adapter.
struct Row;
struct Input;
struct Key;
struct __GOM_CREATE_MUTATION_FIELDS;
struct __gom_create_client_supplied;
struct __gom_prepare_create;
struct __gom_create_input_key_id;
struct __gom_created_row_key_id;
struct __gom_read_created_row;
struct __gom_queue_create_event;
struct GeneratedCreate;
struct GeneratedCreateInsert;
struct GeneratedCreateState;
struct __generated_create_composite_hook_id;
struct __run_generated_create;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "audit_records",
    plural = "AuditRecords",
    append_only = true
)]
pub struct AuditRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "composite_audit_records",
    plural = "CompositeAuditRecords",
    append_only = true
)]
pub struct CompositeAuditRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    sequence: i32,
    label: String,
}

fn main() {}
