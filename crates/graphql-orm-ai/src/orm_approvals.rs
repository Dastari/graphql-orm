//! ORM-backed canonical-preview approval and one-shot consumption lifecycle.

mod consume;
mod decisions;
mod request;
mod service;
mod support;
mod types;
mod views;
mod wait_linkage;
mod wait_reconciliation;

#[cfg(all(test, feature = "sqlite"))]
mod tests_access;
#[cfg(all(test, feature = "sqlite"))]
mod tests_lifecycle;
#[cfg(all(test, feature = "sqlite"))]
mod tests_restore;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;
#[cfg(all(test, feature = "sqlite"))]
mod tests_wait_reconciliation;

pub use service::OrmAiApprovalService;
pub use types::{
    AI_APPROVAL_LIFETIME_CEILING, AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME, AiApprovalServiceLimits,
    AiApprovalWaitPolicyContext, AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiApprovalWaitReconciliationReport, AiConsumedApproval,
    AiRequestedApproval,
};
pub use wait_reconciliation::OrmAiApprovalWaitReconciliationService;

#[cfg(test)]
pub(crate) use support::map_protection;
pub(crate) use support::principal_tenant_permits;
