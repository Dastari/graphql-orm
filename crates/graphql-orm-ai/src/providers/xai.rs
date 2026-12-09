//! Native xAI Responses API adapter.

mod config;
mod provider;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_support;

pub use config::XAiProviderConfig;
pub use provider::XAiProvider;
