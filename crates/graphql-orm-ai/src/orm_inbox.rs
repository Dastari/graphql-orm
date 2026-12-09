//! ORM-backed durable per-principal inbox streams.

mod append;
mod page;
mod pruning;
mod pruning_service;
mod service;
mod stream;

pub(crate) use append::{PreparedAiInboxEvent, append_inbox_event, inbox_stream_id};
pub use pruning_service::{AiInboxPruningLimits, OrmAiInboxPruningService};
pub use service::OrmAiInboxService;
