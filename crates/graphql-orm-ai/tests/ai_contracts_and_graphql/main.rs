//! Consolidated GraphQL surface, security contract, and provider integration tests.

mod attachment_graphql;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod deployment_rule_resolver;
mod harness_control_plane;
#[cfg(feature = "local-harness")]
mod local_harness;
mod project_boundaries;
mod provider_activity;
mod review_graphql;
mod rules_graphql;
mod run_and_restore;
mod security_contracts;
mod tool_registration_contracts;
mod ui_intents;
mod usage_graphql;
