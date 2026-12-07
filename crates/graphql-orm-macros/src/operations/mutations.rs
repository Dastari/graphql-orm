pub(super) mod create;
pub(super) mod delete;
pub(super) mod update;
pub(super) mod upsert;

// Every generated GraphQL write family (standalone create, nested create,
// upsert, single-row update/delete, bulk update/delete, and dependent-delete
// roots/steps) delegates its request admission, entity/target/field checks,
// hook dispatch, transactional DML, and commit effects to the runtime write
// pipeline (`graphql_orm::graphql::orm::write_pipeline` /
// `graphql_orm::__private::write_pipeline`). Generated macro expansions never
// call `MutationContext::__run_generated_write_hook` directly.
