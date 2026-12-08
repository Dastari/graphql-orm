//! ORM-backed owner-isolated attachment intake and lifecycle.

mod artifact_cleanup;
mod cleanup;
mod lifecycle;
mod limits;
mod provider_resolution;
mod service;
mod support;
mod upload;

pub use limits::{AiAttachmentCleanupLimits, AiAttachmentServiceLimits};
pub use service::OrmAiAttachmentService;

#[cfg(test)]
pub(crate) use support::map_protection;
