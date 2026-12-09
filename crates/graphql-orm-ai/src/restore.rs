//! Side-effect-safe restore fact and reconciliation planning contracts.

mod audits;
mod facts;
mod plan;
mod reconciler;

pub use audits::{AiRestoreAuditKind, AiRestoreAuditStatus};
pub use facts::{
    AiCollectedRestoreFacts, AiExternalEffectState, AiRestoreSnapshotFacts,
    AiRestoredCoordinatorCheckpoint, AiRestoredRun,
};
pub use plan::{
    AiCollectedRestorePlan, AiRestoreIssue, AiRestoreIssueSeverity, AiRestorePlan,
    AiRestoredRunAction, AiRestoredRunDisposition,
};
pub use reconciler::AiRestoreReconciler;
#[allow(unused_imports)]
pub(crate) use reconciler::restored_run_disposition;
