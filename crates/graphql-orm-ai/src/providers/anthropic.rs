//! Native Anthropic Messages API adapter.

mod config;
mod dispatch;
mod normalizer;
mod provider;
mod request;
mod sse;
mod wire;

pub use config::AnthropicProviderConfig;
pub use provider::AnthropicProvider;

#[cfg(test)]
mod tests_dns;
#[cfg(test)]
mod tests_entity_references;
#[cfg(test)]
mod tests_normalizer;
#[cfg(test)]
mod tests_provider;
#[cfg(test)]
mod tests_request;
#[cfg(test)]
mod tests_support;
