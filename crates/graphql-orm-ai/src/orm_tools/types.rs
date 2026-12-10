//! Public and internal types for fenced application and consequential tool execution.

mod consequential;
mod context;
mod egress_route;
mod internal;
mod outcomes;

pub(crate) use consequential::NativeApprovalPreparation;
pub use consequential::{
    AiApplicationToolDisposition, AiCanonicalActionPreviewBuilder, AiConsequentialToolCallOutcome,
    AiRequestedConsequentialToolCall,
};
pub use context::{AiApplicationToolCallContext, AiApplicationToolCallLimits};
pub use egress_route::AiToolResultEgressRoute;
#[cfg(test)]
pub(crate) use internal::AutomaticMutationTestFault;
pub(super) use internal::{
    ApprovedExecutionOutcome, BrokerToolOutcome, ToolExecutionOutcome, UnapprovedToolMode,
};
pub use outcomes::{
    AiApplicationToolCallState, AiDurableApplicationToolOutcome, AiPersistedApplicationToolCall,
};
