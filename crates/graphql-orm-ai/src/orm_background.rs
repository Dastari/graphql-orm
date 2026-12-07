//! Fenced OpenAI background-response submission and durable binding.

#![cfg(feature = "provider-openai-core")]

mod graph;
mod receipts;
mod reconciliation;
mod retrieval;
mod submission;
mod terminal;
mod terminal_replay;
mod types;

pub use reconciliation::OrmAiOpenAiBackgroundReconciliationService;
pub use retrieval::OrmAiOpenAiBackgroundRetrievalService;
pub use submission::OrmAiOpenAiBackgroundSubmissionService;
pub use terminal::OrmAiOpenAiBackgroundTerminalService;
pub use types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundReconciliationLimits,
    AiOpenAiBackgroundReconciliationWindows, AiOpenAiBackgroundRetrievalAttempt,
    AiOpenAiBackgroundRetrievalFailure, AiOpenAiBackgroundRetrievalLimits,
    AiOpenAiBackgroundRetrievalObservation, AiOpenAiBackgroundRetrievalRoute,
    AiOpenAiBackgroundSubmission, AiOpenAiBackgroundTerminalOutcome,
};
