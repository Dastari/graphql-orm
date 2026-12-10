use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::super::super::AiCodexAppServerVersionObservation;
use super::super::registration::AiCodexAppServerBootstrapInstructions;
use super::super::turn_input::{AiCodexAppServerDispatchTurn, AiCodexAppServerWebSearchTurnConfig};
use super::run_process::AiCodexAppServerRunProcess;
use crate::{
    AiProviderRunCloseReason, ModelReasoningEffort, ModelToolDefinition,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
};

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
    pub(in super::super) version_observation: AiCodexAppServerVersionObservation,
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

    pub(in super::super) fn force_kill(&self) {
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

    pub(in super::super) async fn create_empty_thread(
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

    pub(in super::super) async fn start_dispatch_turn(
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

    pub(in super::super) async fn delete_thread(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.delete_thread(cursor).await
    }

    pub(in super::super) async fn confirm_thread_absent(
        &self,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.confirm_thread_absent(cursor).await
    }

    pub(in super::super) async fn interrupt(&self) -> Result<(), ProviderError> {
        self.ensure_running()?;
        self.process.interrupt().await
    }

    pub(in super::super) async fn shutdown(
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
pub(in super::super) struct IncompleteCodexDispatch<'a>(
    pub(in super::super) Option<&'a AiCodexAppServerLaunchedProcess>,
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
