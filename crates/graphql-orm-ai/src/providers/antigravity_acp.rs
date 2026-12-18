//! Strict ToS-compliant, interactive-only Antigravity ACP provider (`local_harness:acp:antigravity`).
//!
//! Enforces run-scoped single-prompt execution, `BrokerOnly` isolation with
//! only the three canonical Fixed Broker definitions, native `oauth-personal`
//! authentication with zero host credential access, nonblocking single-instance
//! OS-user leasing, atomic one-use human interactive authorization grants, and
//! a closed production official-binary allowlist (empty in Slice A until an
//! official release proves every required property).

mod broker;
mod launch;
mod profile;
mod provider;
mod registration;
mod usage;

#[cfg(test)]
mod tests;

pub use launch::AiAntigravityAcpPlatform;
pub use provider::{
    AiAntigravityAcpProvider, AiAntigravityInteractiveAuthorizer, AiAntigravityInteractiveGrant,
    AiAntigravityInteractiveGrantRequest, AiAntigravityInteractiveGrantService,
    AiAntigravityUiSessionHandle, AiAntigravityUiSessionObserver,
};
pub use registration::{
    AI_ANTIGRAVITY_ACP_PROFILE_ID, AiAntigravityAcpExecutionMode, AiAntigravityAcpRegistration,
    AiAntigravityAcpReleaseManifestEntry,
};
pub use usage::AiAntigravityAcpUsage;

#[cfg(all(
    test,
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "sqlite"
))]
pub(crate) use provider::tests_support::new_admitted_antigravity_provider_for_coexistence_test;
