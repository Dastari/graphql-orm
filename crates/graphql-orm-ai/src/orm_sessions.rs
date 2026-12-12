//! Durable ORM-backed conversational session service.

mod access;
mod bootstrap;
mod entity_references;
mod execution_selection;
mod lifecycle;
mod limits;
mod message_reads;
mod rename;
mod send_message;
mod service;
mod session_reads;
mod support;

#[cfg(test)]
mod bootstrap_snapshot_tests;
#[cfg(all(test, feature = "sqlite"))]
mod bootstrap_window_tests;

pub use limits::AiSessionServiceLimits;
pub use service::OrmAiSessionService;
pub(crate) use support::{map_protection, normalize_title, session_title_hash, session_view};
