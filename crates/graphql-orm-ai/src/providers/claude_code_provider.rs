//! Exact Claude Code launch profile, version readiness, process factory, and
//! run-scoped provider boundary.

mod dispatch;
mod launch_profile;
mod process;
mod prompt_input;
mod provider;
mod registration;
mod version_readiness;

pub use launch_profile::AiClaudeCodeLaunchProfile;
pub use process::{
    AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory, AiClaudeCodeRunProcess,
};
pub use prompt_input::AiClaudeCodePromptInput;
pub use provider::AiClaudeCodeProvider;
pub use registration::AiClaudeCodeRegistration;
pub use version_readiness::{
    AiClaudeCodeSupportedVersions, AiClaudeCodeVersionObservation, AiClaudeCodeVersionReadiness,
};

#[cfg(test)]
mod tests;
