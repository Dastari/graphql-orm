//! Protected fenced persistence for provisional visible provider batches.

mod activity;
mod batch;
mod limits;
mod service;
mod validation;

pub use limits::AiLiveDeltaPersistenceLimits;
pub use service::OrmAiLiveDeltaService;
