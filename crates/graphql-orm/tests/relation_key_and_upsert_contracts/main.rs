//! Server-only and asymmetric internal relation keys, plus principal-bound upserts.

#[cfg(all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))))]
#[allow(dead_code)]
#[path = "../support/owned_mssql.rs"]
mod owned_mssql;

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

#[cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres"))),
))]
#[path = "../support/graphql_case.rs"]
mod graphql_case;

mod internal_relation_keys;
mod principal_bound_upserts;
mod server_only_relation_keys;
