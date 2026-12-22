//! Trusted Claude Code process, launch-handle, and factory contracts.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

use super::prompt_input::AiClaudeCodePromptInput;
#[cfg(doc)]
use super::provider::AiClaudeCodeProvider;
use super::registration::AiClaudeCodeRegistration;
use super::retained::AiClaudeCodeSessionLaunch;
use super::version_readiness::AiClaudeCodeVersionObservation;
use crate::providers::claude_code::AiClaudeCodeUsage;
use crate::{ProviderDynamicToolResponder, ProviderError, ProviderEventStream};

/// Trusted deployment-owned, strictly typed Claude Code process operations.
///
/// Implementations must use the upstream stream-json codec/actor, never execute
/// tools locally, never open or read credentials in `CLAUDE_CONFIG_DIR`, never
/// replay completed callbacks, and never accept `can_use_tool` or
/// `hook_callback` control requests.
#[async_trait]
pub trait AiClaudeCodeRunProcess: Send + Sync {
    /// Performs the pre-dispatch `initialize` control handshake (and MCP
    /// `tools/list` bootstrap when tools are offered) before any business
    /// input is written.
    ///
    /// # Errors
    ///
    /// Rejects failed startup, handshake drift, or protocol violations.
    async fn initialize(&self) -> Result<(), ProviderError>;

    /// Starts one exact admitted prompt with marker-only text; offered broker
    /// tool calls go only to `responder`.
    ///
    /// # Errors
    ///
    /// Rejects unsupported state, transport failures, and uncertain terminals.
    async fn prompt(
        &self,
        input: Vec<String>,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError>;

    /// Starts one exact admitted prompt and consumes resolved entity-reference
    /// payloads for this one dispatch when opted in.
    ///
    /// [`AiClaudeCodeProvider`] calls this method only for a registration that
    /// opted in with
    /// [`AiClaudeCodeRegistration::with_resolved_entity_reference_delivery`].
    /// The default discards resolved payloads and calls [`Self::prompt`] with
    /// marker-only text.
    ///
    /// # Errors
    ///
    /// Rejects unsupported state, transport failures, and uncertain terminals.
    async fn prompt_dispatch(
        &self,
        input: AiClaudeCodePromptInput,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.prompt(input.into_unavailable_text(), responder).await
    }

    /// Sends an `interrupt` control request for the active turn. This is never
    /// settled cancellation proof and partial context is never reusable.
    ///
    /// # Errors
    ///
    /// Reports transport failure, poisoned write fence, or inactive state.
    async fn interrupt(&self) -> Result<(), ProviderError>;

    /// Whether the user prompt frame write has started crossing transport.
    ///
    /// Defaults conservatively to `true` so custom implementations never
    /// misclassify a possible dispatch as `RejectedBeforeDispatch`.
    fn dispatch_started(&self) -> bool {
        true
    }

    /// Returns the authoritative [`AiClaudeCodeUsage`] decoded from the
    /// completed turn's `result` frame so [`AiClaudeCodeProvider`] can record
    /// `cache_write_input_tokens` and harness attribution through the
    /// crate-private usage-details channel.
    fn take_turn_usage(&self) -> Option<AiClaudeCodeUsage> {
        None
    }

    /// Claude Code session ID of this process.
    ///
    /// A process launched for a retained session returns the ID it was
    /// launched for from the start, and must fail when Claude Code reports any
    /// other session or working directory. A run-scoped process returns the ID
    /// once Claude Code has attested it.
    ///
    /// Defaults to `None`, with which every retained launch is refused.
    fn session_id(&self) -> Option<String> {
        None
    }
}

/// A launched Claude Code process paired with its idempotent synchronous
/// whole-process-tree termination callback.
///
/// Final drop always kills the process tree; graceful transport is never the
/// cleanup backstop.
pub struct AiClaudeCodeLaunchedProcess {
    process: Arc<dyn AiClaudeCodeRunProcess>,
    kill: Box<dyn Fn() + Send + Sync>,
    killed: AtomicBool,
}

impl AiClaudeCodeLaunchedProcess {
    /// Wraps a trusted process with its actual OS whole-tree kill operation.
    pub fn new(
        process: Arc<dyn AiClaudeCodeRunProcess>,
        kill: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            process,
            kill: Box::new(kill),
            killed: AtomicBool::new(false),
        }
    }

    pub(super) fn process(&self) -> &Arc<dyn AiClaudeCodeRunProcess> {
        &self.process
    }

    pub(super) fn is_killed(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }

    pub(super) fn terminate(&self) {
        if !self.killed.swap(true, Ordering::AcqRel) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.kill)()));
        }
    }
}

impl Drop for AiClaudeCodeLaunchedProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Trusted OS launcher for the official unmodified `claude` CLI binary,
/// separate from provider and application authority.
///
/// Implementations must:
/// - execute the exact resolved versioned regular file at
///   [`AiClaudeCodeRegistration::executable_path`] matching
///   [`AiClaudeCodeRegistration::executable_sha256`];
/// - pass [`AiClaudeCodeRegistration::launch_arguments`] verbatim;
/// - call `Command::env_clear()`, set the isolated service-account
///   `CLAUDE_CONFIG_DIR` / `HOME` signed in via `claude auth login` (never
///   reading or copying credentials in crate code, and never passing `--bare`),
///   apply [`super::AiClaudeCodeLaunchProfile::hardening_environment`], and
///   forward only variables admitted by the registration's allowlist;
/// - attest that no managed-policy settings or managed hooks are present
///   (because `--safe-mode` does not disable managed policies);
/// - enforce OS sandbox, memory, CPU, wall-time, and whole-tree kill
///   (including when the `launch` future is cancelled).
#[async_trait]
pub trait AiClaudeCodeProcessFactory: Send + Sync {
    /// True only when the factory has verified executable attestation,
    /// isolated `CLAUDE_CONFIG_DIR` setup, absence of managed policies/hooks,
    /// and OS sandbox readiness for `registration`.
    ///
    /// Defaults to `false` so unreviewed or incomplete launchers fail closed.
    fn admits(&self, _registration: &AiClaudeCodeRegistration) -> bool {
        false
    }

    /// Supplies fresh executable `--version` and SHA-256 attestation when the
    /// registration declares [`super::AiClaudeCodeSupportedVersions`].
    ///
    /// Defaults to [`AiClaudeCodeVersionObservation::missing`], which refuses
    /// launch whenever a supported-version policy is configured.
    fn version_observation(
        &self,
        _registration: &AiClaudeCodeRegistration,
    ) -> AiClaudeCodeVersionObservation {
        AiClaudeCodeVersionObservation::missing()
    }

    /// Launches one isolated `claude` process without business input. The
    /// factory must kill its complete descendant tree if this future is
    /// cancelled.
    ///
    /// # Errors
    ///
    /// Rejects unavailable isolation, identity drift, or process startup
    /// failure.
    async fn launch(
        &self,
        registration: Arc<AiClaudeCodeRegistration>,
    ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError>;

    /// True only when, beyond everything [`Self::admits`] covers, this factory
    /// implements [`Self::launch_retained`] and meets its requirements.
    ///
    /// Defaults to `false`, which keeps retained registrations disabled.
    fn admits_retained_sessions(&self, _registration: &AiClaudeCodeRegistration) -> bool {
        false
    }

    /// True only when [`Self::launch_retained`] sets every variable of
    /// [`AiClaudeCodeSessionLaunch::environment`] exactly, after all others.
    ///
    /// Claude Code also writes files that name the session outside its config
    /// directory, for example MCP logs below the user's cache directory.
    /// Deletion covers them only in the place these variables select.
    ///
    /// Defaults to `false`, which keeps retained registrations disabled.
    fn applies_session_environment(&self, _registration: &AiClaudeCodeRegistration) -> bool {
        false
    }

    /// Launches one process for one retained session, without business input.
    ///
    /// All requirements of this trait apply, with these differences:
    /// - pass [`AiClaudeCodeSessionLaunch::arguments`] verbatim instead of the
    ///   registration's run-scoped arguments;
    /// - start in [`AiClaudeCodeSessionLaunch::working_directory`] and set
    ///   [`AiClaudeCodeSessionLaunch::environment`] last, which replaces the
    ///   `HOME` and `CLAUDE_CONFIG_DIR` of a run-scoped launch. A sandbox must
    ///   show both roots of [`super::AiClaudeCodeRetainedSessions`] at these
    ///   same paths, should expose no other session's working directory, and
    ///   should give the process no other writable directory that persists;
    /// - run as the host's own user with a umask that denies group and other
    ///   writes, or later resumes and deletions refuse the files;
    /// - build the process with
    ///   [`crate::AiClaudeCodeWireProcess::new_retained`];
    /// - the kill callback must end the whole tree before it returns, without
    ///   first closing stdin for a graceful exit. The tree must not outlive the
    ///   host process, because a deletion may follow at once.
    ///
    /// # Errors
    ///
    /// The default returns [`ProviderError::Unsupported`]. Implementations
    /// reject the same conditions as [`Self::launch`].
    async fn launch_retained(
        &self,
        _registration: Arc<AiClaudeCodeRegistration>,
        _launch: AiClaudeCodeSessionLaunch,
    ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}
