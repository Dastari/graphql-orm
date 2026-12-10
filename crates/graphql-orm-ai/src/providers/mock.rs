//! Deterministic provider used for orchestration and security tests.

mod builders;
mod provider;
mod types;
mod wire_capture;

#[cfg(all(test, feature = "sqlite", feature = "provider-openai-core"))]
pub(crate) use types::MockBackgroundRetrievalFailure;
pub use types::MockProvider;
