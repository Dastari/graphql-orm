use std::sync::Arc;

use async_trait::async_trait;

use super::super::super::AiCodexAppServerVersionObservation;
use super::super::registration::{AiCodexAppServerLaunchProfile, AiCodexAppServerRegistration};
use super::launched::AiCodexAppServerLaunchedProcess;
use crate::ProviderError;

/// Trusted deployment seam that launches one reviewed app-server process.
#[async_trait]
pub trait AiCodexAppServerRunProcessFactory: Send + Sync {
    /// Observes the factory-owned verified image without credentials or a model turn.
    /// Follow the isolation, bounds and immutable-image contract on
    /// [`AiCodexAppServerVersionObservation`]. Cancellation must kill the probe tree.
    /// Advisory only: launch must independently attach fresh evidence to its wrapper.
    /// Legacy factories remain compatible until a version declaration is installed.
    async fn observe_version(
        &self,
        _registration: &AiCodexAppServerRegistration,
    ) -> AiCodexAppServerVersionObservation {
        AiCodexAppServerVersionObservation::missing()
    }

    /// Whether the actual launched process preserves the SDK's protected source guards
    /// through every queue and awaits both input and responder delivery authorization
    /// immediately before transport. Legacy dynamic-tool launch support proves neither.
    /// The compatibility default refuses protected-source/typed-image effects.
    fn supports_tool_result_source_delivery(&self) -> bool {
        false
    }
    /// Whether this factory implements one exact closed launch profile.
    ///
    /// The default keeps existing text-only factories compatible and refuses
    /// the experimental dynamic-tools-only profile. A factory may return true
    /// for that profile only when it uses [`AiCodexAppServerLaunchProfile::codex_arguments`]
    /// unchanged and enforces the documented isolated-home, environment,
    /// working-directory, integrity, and process-sandbox requirements.
    fn supports_launch_profile(&self, profile: AiCodexAppServerLaunchProfile) -> bool {
        profile == AiCodexAppServerLaunchProfile::strict_text_only_v1()
    }

    /// Launches and initializes the exact reviewed registration.
    ///
    /// Initialization must not create or resume threads, start model turns, spend
    /// model budget, or forward business content. The pool owns those operations
    /// after admission; maintenance launches receive only strict cleanup operations.
    ///
    /// Return fresh version attestation rather than enforcing the supported-version
    /// declaration here: the pool distinguishes model admission from maintenance
    /// deletion. All existing image integrity and sandbox requirements still apply.
    /// Keep a tree-kill guard during initialization so cancellation also cleans up.
    ///
    /// The factory must directly execute the verified image without a shell,
    /// clear inherited environment and credentials, apply the fixed external
    /// sandbox, deny unreviewed filesystem/network/child-process authority, and
    /// arrange complete process-tree kill on drop.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when launch, integrity verification,
    /// sandboxing, or strict protocol initialization fails.
    async fn launch(
        &self,
        registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError>;
}
