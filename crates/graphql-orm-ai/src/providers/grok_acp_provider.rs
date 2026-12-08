//! Exact Grok ACP launch, provider-run and retained-session boundary.

mod deletion;
mod dispatch;
mod process;
mod prompt_input;
mod provider;
mod registration;

pub use deletion::AiGrokAcpDeletionService;
pub use process::{AiGrokAcpLaunchedProcess, AiGrokAcpProcessFactory, AiGrokAcpRunProcess};
pub use prompt_input::AiGrokAcpPromptInput;
pub use provider::AiGrokAcpProvider;
pub use registration::AiGrokAcpRegistration;

#[cfg(test)]
pub(super) mod tests;
