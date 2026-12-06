//! Host items with the names generated upsert introduces, plus a check that
//! upsert pipeline helpers stay out of wildcard prelude / orm glob exports.
#![allow(dead_code, non_camel_case_types, non_snake_case, non_upper_case_globals, unused_imports)]

mod host {
    pub struct GeneratedUpsert;
    pub struct GeneratedUpsertOutcome;
    pub struct GeneratedUpsertState;
    pub fn __run_generated_upsert() {}
}

use graphql_orm::prelude::*;
use host::*;

const __gom_tx: () = ();
const __gom_keys: () = ();
const __gom_row: () = ();
const __gom_bound_key_0: () = ();

struct __GomUpsertHygieneRecordUpsertAdapter;
struct __GomBoundUpsertHygieneRecordUpsertAdapter;

struct Row;
struct BoundKeys;
struct __GOM_UPSERT_ACKNOWLEDGE;
struct __GOM_HAS_BOUND_KEYS;
struct __GOM_TRANSIENT_ARGUMENT;
struct __gom_upsert_client_supplied;
struct __gom_resolve_principal_keys;
struct __gom_assign_principal_keys;
struct __gom_matches_principal_keys;

struct OwnerKey;

impl PrincipalKeyBinding for OwnerKey {
    type Key = String;

    fn bind(ctx: &async_graphql::Context<'_>) -> async_graphql::Result<Self::Key> {
        Ok(ctx.auth_subject()?.id)
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "upsert_hygiene_records",
    plural = "UpsertHygieneRecords",
    upsert = "code"
)]
pub struct UpsertHygieneRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    #[unique]
    code: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "bound_upsert_hygiene_records",
    plural = "BoundUpsertHygieneRecords",
    upsert = "owner_key",
    upsert_bound_key(field = "owner_key", binding = "OwnerKey"),
    upsert_acknowledge = true,
    mutation_shapes = "upsert"
)]
pub struct BoundUpsertHygieneRecord {
    #[primary_key]
    #[sortable]
    id: String,
    #[graphql_orm(private)]
    #[unique]
    owner_key: String,
    label: String,
}

fn require_host_names() {
    let _: GeneratedUpsert;
    let _: GeneratedUpsertOutcome;
    let _: GeneratedUpsertState;
    __run_generated_upsert();
}

mod orm_glob {
    use super::host::*;
    use graphql_orm::graphql::orm::*;

    fn require_host_names() {
        let _: GeneratedUpsert;
        let _: GeneratedUpsertOutcome;
        let _: GeneratedUpsertState;
        __run_generated_upsert();
    }
}

fn main() {
    require_host_names();
}
