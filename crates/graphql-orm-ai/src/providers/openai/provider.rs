//! Native OpenAI Responses API provider implementation and streaming dispatch.

mod builder;
mod dispatch;
mod options;
mod streaming;
mod types;

pub use types::OpenAiProvider;
