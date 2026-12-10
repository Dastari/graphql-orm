//! Fenced OpenAI background-response submission service.

mod accept;
mod ambiguity;
mod prepare;
mod service;
mod validation;

pub use service::OrmAiOpenAiBackgroundSubmissionService;
