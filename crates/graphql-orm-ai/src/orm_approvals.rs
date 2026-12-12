//! ORM-backed canonical-preview approval and one-shot consumption lifecycle.

mod binding;
mod consume;
mod context;
mod decisions;
mod limits;
mod outcomes;
mod request;
mod service;
mod wait_policy;
mod wait_reconciliation;
mod wait_snapshot;

#[cfg(all(test, feature = "sqlite"))]
mod unit_tests;

pub(super) use binding::map_protection;
pub(crate) use binding::principal_tenant_permits;
pub use limits::{
    AI_APPROVAL_LIFETIME_CEILING, AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME, AiApprovalServiceLimits,
};
pub use outcomes::{AiConsumedApproval, AiRequestedApproval};
pub use service::OrmAiApprovalService;
pub use wait_policy::{
    AiApprovalWaitPolicyContext, AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiApprovalWaitReconciliationReport,
};
pub use wait_reconciliation::OrmAiApprovalWaitReconciliationService;
