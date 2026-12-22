pub mod assurance;
pub mod auth;
#[cfg(feature = "auth-agql")]
pub mod auth_agql;
pub mod errors;
pub mod federation;
/// GraphQL filter inputs and their conversion to ORM predicates.
pub mod filters;
/// Relation batching and selection handling for generated resolvers.
pub mod loaders;
/// Database backends, query and write APIs, schema management, and entity metadata.
pub mod orm;
/// Connection results and helpers for offset and keyset pagination.
pub mod pagination;
/// Compile-time witness for `#[graphql_orm::graphql_policy_object]`.
///
/// Reached by generated code through this absolute path only; it is not part
/// of the prelude.
#[doc(hidden)]
pub mod __policy_object {
    /// Implemented by `#[graphql_orm::graphql_policy_object]` for the struct it
    /// rewrites. ORM derives require it for a `SimpleObject` field
    /// `read_policy`, so the inert marker attribute alone does not stand in for
    /// the guard.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` carries the policy-object marker without `#[graphql_orm::graphql_policy_object]`",
        label = "apply `#[graphql_orm::graphql_policy_object]` before the derives instead of the marker"
    )]
    pub trait Installed {}

    /// Asserts that `T` was rewritten by `graphql_policy_object`.
    pub fn assert_installed<T: Installed>() {}
}
/// Shared input-object and enum glue for generated GraphQL types; generated code only.
#[doc(hidden)]
pub mod input_object;
/// Shared glue for generated relation fields; generated code only.
pub(crate) mod relation_object;
/// Shared body of generated relation resolvers; generated code only.
pub(crate) mod relation_read;
/// Shared glue for generated query and mutation roots; generated code only.
pub(crate) mod root_object;
pub mod structural_auth;
pub mod subscriptions;
/// Shared output glue for generated wrapper objects; generated code only.
#[doc(hidden)]
pub mod wrapper_object;

#[cfg(feature = "runtime-graphql")]
pub mod runtime;

pub mod input_validation;
pub(crate) mod subscription_admission;
