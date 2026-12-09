//! Exact, expiring, one-shot approval bindings for consequential tool calls.

mod access;
mod binding;
mod grant;
mod roots;
mod service;
mod types;

#[cfg(test)]
mod preview_bound_tests;

pub use access::{AiApprovalAccessEvidence, AiApprovalAccessPolicy, AiApprovalAction};
pub(crate) use binding::validate_preview_resources;
pub use binding::{
    AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES, AiApprovalBinding, AiApprovalResourceBinding,
    AiCanonicalActionPreview,
};
pub use grant::{AiApprovalGrant, AiApprovalState, AuthorizedAiApproval, ConsumedAiApproval};
pub use roots::{AiApprovalMutationRoot, AiApprovalQueryRoot};
pub use service::{AI_APPROVAL_RUN_NOT_WAITING, AiApprovalService};
pub use types::{
    AiApprovalConnection, AiApprovalDecision, AiApprovalEdge, AiApprovalView,
    DecideAiApprovalInput, RevokeAiApprovalInput,
};
