//! Entity/row policies, input transforms, repository helpers, and generated/propagated subscriptions.

#[cfg(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))))]
#[allow(dead_code)]
#[path = "../support/owned_postgres.rs"]
mod owned_postgres;

mod app_repository_helpers;
mod entity_policy;
mod generated_subscriptions;
mod propagated_subscriptions;
mod row_policy_and_input_transform;
