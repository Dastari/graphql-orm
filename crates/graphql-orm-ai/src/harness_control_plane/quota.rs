//! Lightweight harness quota/plan-limit snapshot, merge, and pooling contracts.

mod pooling;
mod service;
mod snapshot;
mod update;

#[cfg(doc)]
use super::AiHarnessUsageAccess;

pub use pooling::{
    AiHarnessPooledQuotaView, AiHarnessPooledQuotaWindowView, AiPooledQuotaInstanceWindowView,
    pool_harness_quotas,
};
pub use service::AiHarnessQuotaService;
pub use snapshot::{
    AiHarnessQuotaSnapshot, AiQuotaResetCreditsView, AiQuotaUnavailableReason, AiQuotaWindow,
    AiQuotaWindowKind,
};
pub use update::{
    AiHarnessQuotaUpdate, AiQuotaPatch, apply_quota_update, resolve_quota_after_probe,
};
