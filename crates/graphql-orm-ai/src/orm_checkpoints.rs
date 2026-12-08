//! Protected fenced checkpoints for replay-safe coordinator phases.

mod adopt;
mod native;
mod payloads;
mod persist;
mod service;
mod supervised_batch;
mod supervised_turn;
mod support;
mod tool_media;
mod types;

#[cfg(test)]
mod canonical_argument_tests;

pub use service::OrmAiCoordinatorCheckpointService;
pub use types::{
    AiAdoptedSupervisedProviderTurn, AiAdoptedSupervisedToolBatch, AiCoordinatorCheckpointLimits,
    AiProtectedSupervisedToolBatch,
};
