//! Exact-reference OpenAI file and stored-response deletion boundaries.

mod files_config;
mod files_ops;
mod stored_responses_config;
mod stored_responses_ops;

pub use files_config::OpenAiFileDeletionService;
pub use stored_responses_config::{
    OpenAiStoredResponseDeletion, OpenAiStoredResponseDeletionService,
};
