//! Native deployment-authorized Ollama chat adapter.

mod provider;
mod request;
mod stream;

#[cfg(test)]
mod tests;

pub use provider::{OllamaProvider, OllamaProviderConfig};
