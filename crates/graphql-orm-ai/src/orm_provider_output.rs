//! Fenced, content-protected persistence for completed provider turns.

#[cfg(feature = "provider-openai-core")]
mod background;
mod blocks;
mod protection;
mod service;
mod types;

#[cfg(test)]
mod tests;

#[cfg(feature = "provider-openai-core")]
pub(crate) use background::{
    BackgroundProviderOutputPreparation, prepare_background_provider_output,
};
pub use service::OrmAiProviderOutputService;
pub use types::{AiPersistedProviderOutput, AiProviderOutputLimits};
