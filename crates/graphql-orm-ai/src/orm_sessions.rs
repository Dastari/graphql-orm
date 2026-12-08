//! Durable ORM-backed conversational session service.

mod bootstrap;
mod entity_references;
mod lifecycle;
mod messages;
mod mutations;
mod reads;
mod service;
mod support;
mod types;

#[cfg(test)]
mod bootstrap_snapshot_tests;
#[cfg(all(test, feature = "sqlite"))]
mod bootstrap_window_tests;

pub use service::OrmAiSessionService;
pub(crate) use support::{map_protection, normalize_title, session_title_hash, session_view};
pub use types::AiSessionServiceLimits;
