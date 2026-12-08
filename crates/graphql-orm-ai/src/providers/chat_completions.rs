//! Explicitly profiled OpenAI Chat Completions-compatible adapter.
//!
//! Many self-hosted and local model servers (Ollama, LM Studio, vLLM,
//! llama.cpp server, LocalAI and gateways) expose only
//! `POST /v1/chat/completions` with `chat.completion.chunk` server-sent
//! events. Every turn is a stateless replay of the bounded conversation; the
//! endpoint never retains provider state for the engine.

mod config;
mod constants;
mod normalizer;
mod provider;
mod request;

#[cfg(test)]
mod tests_normalizer;
#[cfg(test)]
mod tests_security;
#[cfg(test)]
mod tests_streaming;
#[cfg(test)]
mod tests_support;

pub use config::{ChatCompletionsCapabilities, ChatCompletionsProviderConfig};
pub use provider::ChatCompletionsProvider;
