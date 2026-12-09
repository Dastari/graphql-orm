//! Atomic terminal consumption and output persistence for OpenAI background responses.

mod commit;
mod output;
mod service;
mod validation;

pub use service::OrmAiOpenAiBackgroundTerminalService;
pub(super) use validation::{
    background_terminal_identity, validate_observation_submission_binding,
    validate_terminal_budget_binding,
};
