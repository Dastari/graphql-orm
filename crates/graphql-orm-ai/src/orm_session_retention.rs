//! ORM-only bounded pruning of protected session, tool, checkpoint, and message content.

mod checkpoints;
mod expired_checkpoints;
mod finalize;
mod limits;
mod native_checkpoints;
mod provider_session;
mod prune;
mod service;
mod stored_responses;
mod support;
mod tool_cleanup;
mod validation;

#[cfg(test)]
mod tests_answered_retry;
#[cfg(all(test, feature = "sqlite"))]
mod tests_attachments;
#[cfg(test)]
mod tests_deleted_purge_parity;
#[cfg(test)]
mod tests_failed_run_retry;
#[cfg(all(test, feature = "sqlite"))]
mod tests_native_checkpoints;
#[cfg(test)]
mod tests_retry_after_cancel;
#[cfg(test)]
mod tests_retry_evidence;
#[cfg(test)]
mod tests_review_parity;
#[cfg(all(test, feature = "sqlite"))]
mod tests_session_pruning;
#[cfg(all(test, feature = "sqlite"))]
mod tests_stored_responses;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;
#[cfg(all(test, feature = "sqlite"))]
mod tests_tool_and_raw;

pub use limits::AiSessionRetentionLimits;
pub use service::OrmAiSessionRetentionService;

pub(crate) use stored_responses::record_retained_provider_response;
pub(crate) use validation::{
    attachment_retention_cleanup_pending, session_scope, valid_policy, validate_attachment,
    validate_attachment_artifact, validate_session,
};
