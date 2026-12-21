//! Exact Claude Code launch profile, version readiness, process factory, and
//! provider boundary for run-scoped and opt-in retained sessions.

mod deletion;
mod dispatch;
mod launch_profile;
mod process;
mod prompt_input;
mod provider;
mod registration;
mod retained;
mod retained_store;
mod version_readiness;

pub use deletion::AiClaudeCodeDeletionService;
pub use launch_profile::AiClaudeCodeLaunchProfile;
pub use process::{
    AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory, AiClaudeCodeRunProcess,
};
pub use prompt_input::AiClaudeCodePromptInput;
pub use provider::AiClaudeCodeProvider;
pub use registration::AiClaudeCodeRegistration;
pub use retained::{AiClaudeCodeRetainedSessions, AiClaudeCodeSessionLaunch};
pub use version_readiness::{
    AiClaudeCodeSupportedVersions, AiClaudeCodeVersionObservation, AiClaudeCodeVersionReadiness,
};

#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
mod tests_retained;
#[cfg(all(test, unix))]
pub(crate) mod tests_retained_support;
