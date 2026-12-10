use std::sync::Arc;

use async_trait::async_trait;

#[cfg(doc)]
use super::super::protocol_actor::AiCodexAppServerProtocolActor;
use super::super::registration::AiCodexAppServerBootstrapInstructions;
use super::super::turn_input::{
    AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig,
};
#[cfg(doc)]
use super::launched::AiCodexAppServerLaunchedProcess;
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
