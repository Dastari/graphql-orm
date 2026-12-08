//! Runtime construction, hard boundaries, and startup readiness.

mod approval_binding;
mod builder;
mod compaction;
mod core;
mod egress;
mod mutations;
mod provider_dispatch;
mod provider_lifecycle;
mod readiness;
mod tools;
mod types;

#[cfg(all(test, feature = "sqlite"))]
use crate::{
    AiApprovalBinding, AiError, AiGeneratedGraphqlTargetPolicySet,
    AiRegisteredToolExecutionBinding, AiToolCatalog, AiToolDescriptor, AiToolId,
    ConsumedAiApproval, GraphqlInvocationContext, ToolGraphqlRequest, ToolMaturity,
};
#[cfg(all(test, feature = "sqlite"))]
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;

#[cfg(all(test, feature = "sqlite"))]
mod dependent_effect_guard_tests;
#[cfg(test)]
mod mutation_binding_tests;

pub(crate) use approval_binding::is_automatic_application_mutation;
pub use builder::AiRuntimeBuilder;
pub(crate) use compaction::CompactionDispatchAdmission;
pub use core::AiRuntime;
pub(crate) use readiness::ai_schema_module_fingerprint;
pub use readiness::{AiRuntimeReadinessProof, AiRuntimeReadinessReport, AiRuntimeStartGate};
pub use types::{AiPreparedGraphqlMutation, AiToolExecutionResult, AiToolPreauthorization};
