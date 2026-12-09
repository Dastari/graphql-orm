//! Normalized provider tool-call and turn-result contracts.

mod checkpoint;
mod continuation;
mod provider_session;
#[cfg(test)]
mod test_support;
mod types;

pub use types::{AiProviderCallResult, AiProviderToolCall};
