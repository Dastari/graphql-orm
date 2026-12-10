//! Trusted Grok ACP process, launch-handle, and factory contracts.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

use super::prompt_input::AiGrokAcpPromptInput;
#[cfg(doc)]
use super::provider::AiGrokAcpProvider;
use super::registration::AiGrokAcpRegistration;
use crate::{
    AiProviderSessionCursor, ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
};

/// Trusted deployment-owned, strictly typed Grok process operations.
/// Implementations must use the upstream ACP codec/actor, never execute tools,
/// disclose credentials, replay completed callbacks, or infer session absence
/// from process death. Input is admitted only after durable cursor binding.
#[async_trait]
pub trait AiGrokAcpRunProcess: Send + Sync {
    /// Creates an empty session with only registration bootstrap and tools.
    ///
    /// # Errors
    /// Rejects failed authentication, configuration or protocol validation.
    async fn create_empty_session(&self) -> Result<AiProviderSessionCursor, ProviderError>;
    /// Loads the exact retained cursor, checks frozen profile/model/effort and
    /// discards history notifications without routing callbacks or user input.
    ///
    /// # Errors
    /// Rejects missing sessions, replay callbacks or frozen-profile drift.
    async fn resume_session(&self, cursor: &AiProviderSessionCursor) -> Result<(), ProviderError>;
    /// Starts one exact admitted prompt; custom calls go only to `responder`.
    /// Must enforce the immutable model-round limit before execution.
    ///
    /// # Errors
    /// Rejects unsupported state, transport failures and uncertain terminals.
    async fn prompt(
        &self,
        input: Vec<String>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError>;
    /// Starts one exact admitted prompt and consumes what its entity
    /// references resolved to for this one dispatch.
    ///
    /// [`AiGrokAcpProvider`] calls this method only for a registration that
    /// opted in with
    /// [`AiGrokAcpRegistration::with_resolved_entity_reference_delivery`];
    /// otherwise it calls [`Self::prompt`] with markers. The default discards
    /// everything resolved and calls [`Self::prompt`] with text in which
    /// every entity reference is the unavailable marker, so a process
    /// written before this method existed keeps sending markers.
    ///
    /// A process that overrides it must call
    /// [`AiGrokAcpPromptInput::into_wire_text`] immediately before its one
    /// `session/prompt` write, follow the deadline rules documented there,
    /// and must not copy that text into anything that is cloned, stored,
    /// logged, queued or retried.
    ///
    /// # Errors
    /// Rejects unsupported state, transport failures and uncertain terminals.
    async fn prompt_dispatch(
        &self,
        input: AiGrokAcpPromptInput,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.prompt(input.into_unavailable_text(), responder).await
    }
    /// Sends `session/cancel` for this exact live session. This is not settled
    /// cancellation proof and must not report partial context as reusable.
    ///
    /// # Errors
    /// Reports transport failure or a missing active session.
    async fn cancel(&self) -> Result<(), ProviderError>;
    /// Deletes this exact session and authoritatively confirms durable absence.
    /// Unsupported or ambiguous deletion must return an error.
    ///
    /// # Errors
    /// Rejects unsupported, failed or non-authoritative absence evidence.
    async fn delete_session(&self, cursor: &AiProviderSessionCursor) -> Result<(), ProviderError>;
}

/// A process and idempotent synchronous whole-tree termination callback.
/// Final drop always kills; graceful transport is never the cleanup backstop.
pub struct AiGrokAcpLaunchedProcess {
    process: Arc<dyn AiGrokAcpRunProcess>,
    kill: Box<dyn Fn() + Send + Sync>,
    killed: AtomicBool,
}

impl AiGrokAcpLaunchedProcess {
    /// Wraps a trusted process with its actual OS process-tree kill operation.
    pub fn new(
        process: Arc<dyn AiGrokAcpRunProcess>,
        kill: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            process,
            kill: Box::new(kill),
            killed: AtomicBool::new(false),
        }
    }

    pub(super) fn process(&self) -> &Arc<dyn AiGrokAcpRunProcess> {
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

impl Drop for AiGrokAcpLaunchedProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Trusted OS launcher, separate from provider and application authority.
/// Verify and execute the same digest; clear ambient environment; isolate
/// home/cwd; expose only the explicitly authorized existing managed login;
/// disable API-key fallback, hooks/plugins/instructions/other MCP/native tools,
/// web search, subagents, telemetry payloads and unmetered side-model work.
/// Enforce the registration's model-round limit plus process,
/// memory, CPU, output and wall time. Never mutate authentication or billing.
#[async_trait]
pub trait AiGrokAcpProcessFactory: Send + Sync {
    /// True only with reviewed exact-version live evidence for every launch,
    /// budget, tool, resume, cancellation and deletion property above.
    /// Default false keeps incomplete implementations unavailable.
    fn admits(&self, _registration: &AiGrokAcpRegistration) -> bool {
        false
    }
    /// Launches one isolated process without business input. The factory must
    /// kill its complete descendant tree if this future is cancelled.
    ///
    /// # Errors
    /// Rejects unavailable isolation, identity drift or process startup failure.
    async fn launch(
        &self,
        registration: Arc<AiGrokAcpRegistration>,
    ) -> Result<AiGrokAcpLaunchedProcess, ProviderError>;
}
