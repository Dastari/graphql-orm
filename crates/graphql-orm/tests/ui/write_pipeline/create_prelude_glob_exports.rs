//! Standalone create runtime helpers stay out of wildcard exports,
//! so downstream glob imports do not collide with host items of those names.
#![allow(dead_code, non_snake_case, unused_imports)]

mod host {
    pub struct GeneratedCreate;
    pub struct GeneratedCreateInsert;
    pub struct GeneratedCreateState;
    pub fn __generated_create_composite_hook_id() {}
    pub fn __run_generated_create() {}
}

use graphql_orm::prelude::*;
use host::*;

fn require_host_names() {
    let _: GeneratedCreate;
    let _: GeneratedCreateInsert;
    let _: GeneratedCreateState;
    __generated_create_composite_hook_id();
    __run_generated_create();
}

mod orm_glob {
    use super::host::*;
    use graphql_orm::graphql::orm::*;

    fn require_host_names() {
        let _: GeneratedCreate;
        let _: GeneratedCreateInsert;
        let _: GeneratedCreateState;
        __generated_create_composite_hook_id();
        __run_generated_create();
    }
}

fn main() {}
