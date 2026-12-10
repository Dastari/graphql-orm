//! Current-authority, exact-egress OpenAI background-response retrieval service.

mod authority;
mod binding;
mod classification;
mod egress;
mod service;

pub use service::OrmAiOpenAiBackgroundRetrievalService;
