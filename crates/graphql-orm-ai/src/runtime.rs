//! Runtime construction, hard boundaries, and startup readiness.

mod accessors;
mod builder;
mod compaction;
mod egress;
mod mutation_capabilities;
mod provider_dispatch;
mod provider_lifecycle;
mod provider_registry;
mod query_capabilities;
mod readiness;
mod subscriptions;
mod tool_execution;
mod types;

#[cfg(all(test, feature = "sqlite"))]
mod dependent_effect_guard_tests;
#[cfg(test)]
mod mutation_binding_tests;
#[cfg(test)]
mod principal_outage_tests;

pub use builder::AiRuntimeBuilder;
pub(crate) use compaction::CompactionDispatchAdmission;
pub(crate) use readiness::ai_schema_module_fingerprint;
pub use readiness::{AiRuntimeReadinessProof, AiRuntimeReadinessReport, AiRuntimeStartGate};
pub(crate) use tool_execution::is_automatic_application_mutation;
pub use types::{
    AiPreparedGraphqlMutation, AiRuntime, AiToolExecutionResult, AiToolPreauthorization,
};
