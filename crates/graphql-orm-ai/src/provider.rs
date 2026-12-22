//! Provider-neutral model adapter contract.

mod adapter;
mod adapter_id;
mod background;
mod capabilities;
mod context;
mod dynamic_tools;
mod errors;
mod events;
mod request;
mod tools;

#[cfg(test)]
mod safe_failure_tests;
#[cfg(all(test, feature = "sqlite"))]
mod tool_offer_tests;

pub use adapter::AiProvider;
pub use adapter_id::ProviderAdapterId;
pub(crate) use adapter_id::{ProviderAdapterMap, valid_profile_id};
pub use background::{
    ProviderBackgroundBinding, ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderBackgroundStatus, ProviderBackgroundSubmission,
    ProviderBackgroundUsage,
};
pub use capabilities::{
    ModelReasoningEffort, ModelReasoningEffortProfile, ModelReasoningSummaryRequest,
    ProviderCapabilities, ProviderKind,
};
pub use context::{AI_EGRESS_RETENTION_PROVIDER_RESPONSE, ProviderRequestContext};
pub(crate) use context::{CONTEXT_COMPACTION_PURPOSE, UsageDetailsChannel};
pub use dynamic_tools::{
    AI_APPLICATION_TOOL_FAILURE_VERSION, AiApplicationToolFailureCode,
    AiApplicationToolFailureEnvelope, ProviderDynamicToolCall, ProviderDynamicToolResponder,
    ProviderDynamicToolResult, ProviderInvalidDynamicToolCall,
    classify_safe_application_tool_error,
};
pub use errors::{
    AiProviderBoundTurnRejection, AiProviderFailureCategory, AiProviderFailureDiagnosticSink,
    AiProviderLaunchRefusal, AiProviderRetainedTurnRejection, AiProviderUnusedSessionReason,
    ProviderError,
};
pub use events::{
    AiProviderDispatchOutcome, AiProviderDispatchPhase, ProviderCitation, ProviderEvent,
    ProviderEventStream,
};
pub(crate) use request::tool_result_egress_bytes;
pub use request::{
    ModelContinuation, ModelContinuationMode, ModelConversationMessage, ModelConversationToolCall,
    ModelInputBlock, ModelRequest,
};
pub(crate) use request::{native_approved_outcome_hash, valid_web_domain};
use request::{tool_result_values, valid_provider_reference};
pub(crate) use tools::ModelToolOffer;
pub use tools::{ModelBuiltinTool, ModelToolDefinition, ModelWebSearchDomainPolicy};
