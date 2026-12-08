//! Fenced, protected execution of explicitly registered application tools.

mod application;
mod broker;
mod broker_support;
mod consequential;
mod consequential_execution;
mod consequential_native;
mod execution;
mod media;
mod native_preflight;
mod support;
mod task_context;
mod types;
mod unexecuted_failure;

#[cfg(test)]
mod broker_correction_tests;

pub use application::OrmAiApplicationToolCallService;
pub use consequential::OrmAiConsequentialToolCallService;
pub(crate) use native_preflight::{
    NativePreflightRefusal, NativeToolClassification, native_preflight_failure_code,
};
pub(crate) use support::{canonical_json_hash, provider_call_key};
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use types::AutomaticMutationTestFault;
pub(crate) use types::NativeApprovalPreparation;
pub use types::{
    AiApplicationToolCallContext, AiApplicationToolCallLimits, AiApplicationToolCallState,
    AiApplicationToolDisposition, AiCanonicalActionPreviewBuilder, AiConsequentialToolCallOutcome,
    AiDurableApplicationToolOutcome, AiPersistedApplicationToolCall,
    AiRequestedConsequentialToolCall, AiToolResultEgressRoute,
};
