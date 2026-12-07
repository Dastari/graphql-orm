use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

use super::super::AiCodexAppServerVersionObservation;
#[cfg(doc)]
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::registration::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerLaunchProfile,
    AiCodexAppServerRegistration,
};
use super::turn_input::{
    AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig,
};
use crate::{
    AiProviderRunCloseReason, ModelReasoningEffort, ModelToolDefinition,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
};

/// One launched app-server process owned by an exact run binding.
///
/// Implementations must expose only the reviewed typed operations below. They
/// must not expose a generic JSON-RPC method, must reject forbidden or unknown
/// inbound traffic, and must be wrapped in
/// [`AiCodexAppServerLaunchedProcess`] with an exact process-tree kill action.
#[async_trait]
pub trait AiCodexAppServerRunProcess: Send + Sync {
    /// Creates one durable empty provider thread and returns its opaque cursor.
    ///
    /// Only the immutable registration-bound bootstrap and reviewed dynamic
    /// tool definitions may enter the thread before the caller durably binds
    /// it. No user input, request-local instruction, route context, secret, or
    /// resolver output is permitted. App-server cannot add dynamic tools
    /// during `thread/resume`; implementations must transmit exactly the
    /// supplied bootstrap and definitions or reject them.
    async fn create_empty_thread(
        &self,
        _model: &str,
        _reasoning_effort: ModelReasoningEffort,
        _bootstrap: &AiCodexAppServerBootstrapInstructions,
        _dynamic_tools: Vec<ModelToolDefinition>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Creates one durable empty provider thread with optional native search.
    ///
    /// The default preserves disabled-search consumers by delegating `None`
    /// to [`Self::create_empty_thread`]. Implementations must override this
    /// method before accepting an enabled search configuration.
    async fn create_empty_thread_with_web_search(
        &self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if web_search.is_some() {
            return Err(ProviderError::Unsupported);
        }
        self.create_empty_thread(model, reasoning_effort, bootstrap, dynamic_tools)
            .await
    }

    /// Starts the exact fresh, newly bound, or retained turn for this dispatch.
    ///
    /// The default delegates to the existing process method for the session's
    /// activation and responder, using marker-only input. An override must
    /// preserve the same thread, tool, source reauthorization and event guards.
    /// Use [`AiCodexAppServerProtocolActor::write_dispatch_turn`] with exclusive
    /// access to the child's stdin after setup and any queueing. Pending
    /// writes on that transport must honor process termination. Await the
    /// write before returning the event stream. Treat raw inbound frames as
    /// protected. The actor only filters known user-message echoes and thread
    /// previews.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error if the turn cannot start or the transport
    /// cannot complete its write. A failed or cancelled resolved write
    /// forcibly terminates the process.
    async fn start_dispatch_turn(
        &self,
        dispatch: AiCodexAppServerDispatchTurn<'_>,
        session: Option<crate::AiOpenedProviderSession>,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let input = dispatch.input;
        match (session, responder) {
            (None, None) => self.start_fresh_turn(input).await,
            (None, Some(responder)) => self.start_dynamic_turn(input, responder).await,
            (Some(session), responder) => match (session.activation(), responder) {
                (crate::AiProviderSessionActivation::NewlyBoundEmpty, None) => {
                    self.start_bound_turn(session, input).await
                }
                (crate::AiProviderSessionActivation::NewlyBoundEmpty, Some(responder)) => {
                    self.start_bound_dynamic_turn(session, input, responder)
                        .await
                }
                (crate::AiProviderSessionActivation::ExistingRetained, None) => {
                    self.start_retained_turn(session, input).await
                }
                (crate::AiProviderSessionActivation::ExistingRetained, Some(responder)) => {
                    self.start_retained_dynamic_turn(session, input, responder)
                        .await
                }
            },
        }
    }

    /// Starts one fresh, text-only thread/turn on the retained process.
    ///
    /// The implementation must enforce the supplied output-token ceiling or
    /// reject the request before starting it. It must normalize only visible
    /// assistant text and authoritative usage/completion events, and abort the
    /// process on every forbidden or unknown protocol event, except an explicitly
    /// opted-in `IgnoredNotification` from the reviewed actor policy. That result
    /// must emit no event and cannot reset liveness or extend a deadline.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for protocol, transport, resource, usage,
    /// or normalized-event failure.
    async fn start_fresh_turn(
        &self,
        input: AiCodexAppServerTurnInput,
    ) -> Result<ProviderEventStream, ProviderError>;

    /// Starts one fresh thread/turn with experimental native dynamic tools.
    ///
    /// The process must advertise only `input.tools()`, forward each exact
    /// `item/tool/call` request to `responder`, and write only the returned
    /// response to app-server. It must not execute, route, or discover tools
    /// itself. Implementations that have not reviewed this protocol remain
    /// fail-closed.
    async fn start_dynamic_turn(
        &self,
        _input: AiCodexAppServerTurnInput,
        _responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Starts the first text-only turn directly on the exact empty thread
    /// created and durably bound for this run.
    ///
    /// Implementations must not issue `thread/resume`. The supplied opened
    /// session is crate-fenced to the same run and cursor, and the process
    /// pool admits this operation only once on the exact process that created
    /// the empty thread.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when the exact loaded thread, cursor,
    /// frozen configuration, or turn cannot be honored.
    async fn start_bound_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _input: AiCodexAppServerTurnInput,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Starts the first experimental dynamic-tool turn directly on the exact
    /// empty thread created and durably bound for this run.
    ///
    /// Implementations must not issue `thread/resume` and must preserve the
    /// exact frozen tool definitions installed during empty-thread creation.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when the exact loaded thread, cursor,
    /// frozen tool definitions, responder, or turn cannot be honored.
    async fn start_bound_dynamic_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _input: AiCodexAppServerTurnInput,
        _responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Resumes one exact opened provider-session cursor and starts a text-only
    /// turn on it.
    async fn start_retained_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _input: AiCodexAppServerTurnInput,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Resumes one exact opened provider-session cursor and starts an
    /// experimental dynamic-tool turn on it.
    async fn start_retained_dynamic_turn(
        &self,
        _session: crate::AiOpenedProviderSession,
        _input: AiCodexAppServerTurnInput,
        _responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Deletes or authoritatively confirms absence of one exact provider
    /// thread cursor.
    async fn delete_thread(
        &self,
        _cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Authoritatively confirms that one exact provider thread cursor is
    /// absent from the complete provider state index.
    ///
    /// Implementations must use
    /// [`AiCodexAppServerProtocolActor::begin_thread_absence_confirmation`]
    /// and drive only its content-free continuation outcomes to completion.
    /// They must never log, retain, or expose raw thread-list frames or any
    /// provider-authored thread metadata. The default remains fail-closed for
    /// hosts that have not implemented the reviewed state-index protocol.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error unless the actor exhausts both active and
    /// archived state-index partitions without observing the exact cursor.
    async fn confirm_thread_absent(
        &self,
        _cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Interrupts the exact active turn.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when interruption cannot be requested or
    /// confirmed within the process boundary.
    async fn interrupt(&self) -> Result<(), ProviderError>;

    /// Attempts bounded graceful shutdown of the complete process tree.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when shutdown cannot be confirmed. Drop
    /// of the crate-owned launched-process wrapper still synchronously invokes
    /// forced process-tree termination.
    async fn shutdown(&self, reason: AiProviderRunCloseReason) -> Result<(), ProviderError>;
}

/// Crate-owned launched-process handle with mandatory synchronous drop-kill.
///
/// The callback must own an exact operating-system process-tree handle rather
/// than an unresolved PID and must be idempotent after graceful shutdown. The
/// wrapper invokes it on every final drop, including unwind, task abortion,
/// stream abandonment, startup failure, and shutdown timeout.
pub struct AiCodexAppServerLaunchedProcess {
    process: Arc<dyn AiCodexAppServerRunProcess>,
    kill_on_drop: Arc<dyn Fn() + Send + Sync>,
    kill_requested: AtomicBool,
    pub(super) version_observation: AiCodexAppServerVersionObservation,
}

impl std::fmt::Debug for AiCodexAppServerLaunchedProcess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerLaunchedProcess")
            .field("process", &"<sandboxed-process-tree>")
            .finish_non_exhaustive()
    }
}

impl AiCodexAppServerLaunchedProcess {
    /// Wraps one process actor and its mandatory synchronous tree-kill action.
    ///
    /// The factory remains responsible for constructing the callback from an
    /// exact race-safe child/process-group/job-object handle and for proving
    /// that invoking it cannot target a replacement process.
    pub fn new(
        process: Arc<dyn AiCodexAppServerRunProcess>,
        kill_on_drop: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            process,
            kill_on_drop,
            kill_requested: AtomicBool::new(false),
            version_observation: AiCodexAppServerVersionObservation::missing(),
        }
    }

    /// Attests fresh version evidence bound to this exact launched executable image.
    /// The trusted factory must preserve the immutable verified image through probing
    /// and execution; an observation of a replaceable path is insufficient.
    #[must_use]
    pub fn with_version_observation(
        mut self,
        observation: AiCodexAppServerVersionObservation,
    ) -> Self {
        self.version_observation = observation;
        self
    }

    pub(super) fn force_kill(&self) {
        if self
            .kill_requested
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (self.kill_on_drop)();
            }));
        }
    }

    fn ensure_running(&self) -> Result<(), ProviderError> {
        if self.kill_requested.load(Ordering::Acquire) {
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }

    pub(super) async fn create_empty_thread(
        &self,
        model: &str,
        reasoning_effort: ModelReasoningEffort,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        self.ensure_running()?;
        self.process
            .create_empty_thread_with_web_search(
                model,
                reasoning_effort,
                bootstrap,
                dynamic_tools,
                web_search,
            )
            .await
    }

    pub(super) async fn start_dispatch_turn(
        &self,
        dispatch: AiCodexAppServerDispatchTurn<'_>,
        session: Option<crate::AiOpenedProviderSession>,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.ensure_running()?;
        let dispatch = AiCodexAppServerDispatchTurn {
            process: Some(self),
            ..dispatch
        };
        self.process
            .start_dispatch_turn(dispatch, session, responder)
            .await
    }

    pub(super) async fn delete_thread(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.delete_thread(cursor).await
    }

    pub(super) async fn confirm_thread_absent(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.confirm_thread_absent(cursor).await
    }

    pub(super) async fn interrupt(&self) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.interrupt().await
    }

    pub(super) async fn shutdown(
        &self,
        reason: AiProviderRunCloseReason,
    ) -> Result<(), ProviderError> {
        if self.kill_requested.load(Ordering::Acquire) {
            return Ok(());
        }
        self.process.shutdown(reason).await
    }
}

// If the write may have begun, cancellation or an error must discard the
// process before the pool can attempt a graceful shutdown on the same pipe.
pub(super) struct IncompleteCodexDispatch<'a>(
    pub(super) Option<&'a AiCodexAppServerLaunchedProcess>,
);

impl Drop for IncompleteCodexDispatch<'_> {
    fn drop(&mut self) {
        if let Some(process) = self.0 {
            process.force_kill();
        }
    }
}

impl Drop for AiCodexAppServerLaunchedProcess {
    fn drop(&mut self) {
        self.force_kill();
    }
}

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
