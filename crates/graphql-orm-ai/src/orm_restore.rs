//! Bounded database-derived restore fact collection.

mod attachment_audit;
mod attachment_validation;
mod collector;
mod facts;
mod limits;
mod paging;
mod policy_audit;
#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub use collector::OrmAiRestoreFactCollector;
#[allow(unused_imports)]
pub(crate) use facts::classify_restored_run;
pub use limits::{
    AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits, AiRestorePolicyAuditLimits,
};
