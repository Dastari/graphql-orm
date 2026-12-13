//! Validated result of one provider call.

mod checkpoint;
mod continuation;
mod provider_session;
#[cfg(test)]
mod test_support;
mod types;

pub use types::{AiProviderCallResult, AiProviderToolCall};
