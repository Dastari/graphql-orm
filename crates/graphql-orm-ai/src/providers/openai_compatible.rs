//! Explicitly profiled OpenAI-compatible Responses adapter.

mod config;
mod provider;

#[cfg(test)]
mod tests_dns;
#[cfg(test)]
mod tests_profile_and_continuation;
#[cfg(test)]
mod tests_support;

pub use config::{OpenAiCompatibleCapabilities, OpenAiCompatibleProviderConfig};
pub use provider::OpenAiCompatibleProvider;
