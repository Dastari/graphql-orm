//! Configuration types for the native Ollama chat adapter.

use std::time::Duration;

use super::constants::DEFAULT_MAXIMUM_STREAM_CHUNKS;

/// Native Ollama adapter configuration.
///
/// The endpoint is deployment configuration, not model input. Construction
/// still requires an [`crate::AiProviderEndpointPolicy`] decision; this value
/// alone proves neither SSRF safety nor network isolation.
#[derive(Clone)]
pub struct OllamaProviderConfig {
    /// Deployment-configured Ollama origin. Only a root `http`/`https` origin
    /// with no credentials, query, or fragment is accepted.
    pub base_url: String,
    /// Overall HTTP request/stream timeout.
    pub timeout: Duration,
    /// How long Ollama may retain the loaded model in memory after a request.
    /// This is not provider response retention.
    pub keep_alive: Duration,
    /// Deployment ceiling on transport chunks. Each request allows four chunks
    /// per maximum output token plus 1,024 framing chunks, up to this ceiling.
    /// Unbounded-token requests use the ceiling. Default: 1,048,576.
    pub maximum_stream_chunks: usize,
}

impl OllamaProviderConfig {
    /// Creates local-provider defaults with a two-minute request timeout and
    /// five-minute model keep-alive.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            timeout: Duration::from_secs(120),
            keep_alive: Duration::from_secs(300),
            maximum_stream_chunks: DEFAULT_MAXIMUM_STREAM_CHUNKS,
        }
    }
}

impl std::fmt::Debug for OllamaProviderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OllamaProviderConfig")
            .field("base_url", &"<deployment-configured>")
            .field("timeout", &self.timeout)
            .field("keep_alive", &self.keep_alive)
            .field("maximum_stream_chunks", &self.maximum_stream_chunks)
            .finish()
    }
}
