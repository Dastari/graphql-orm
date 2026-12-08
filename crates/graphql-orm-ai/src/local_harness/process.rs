use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;

use crate::ProviderError;

use super::registration::AiLocalHarnessRegistration;

/// Non-sensitive local process transport failure.
///
/// Variants intentionally contain no stderr, command, path, request, or
/// environment text. Launchers must place any redacted diagnostics in a
/// deployment-owned sink rather than return raw process data.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiLocalHarnessProcessError {
    /// Process could not be safely launched or became unavailable.
    #[error("local harness process unavailable")]
    Unavailable,
    /// Bounded input could not be delivered completely.
    #[error("local harness input failed")]
    InputFailed,
    /// Output transport failed.
    #[error("local harness output failed")]
    OutputFailed,
    /// Process cancellation/termination was requested.
    #[error("local harness process cancelled")]
    Cancelled,
}

/// One raw process observation delivered to the bounded protocol driver.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiLocalHarnessProcessOutput {
    /// Arbitrarily chunked stdout bytes.
    Stdout(Vec<u8>),
    /// Arbitrarily chunked stderr bytes. Content is counted and discarded.
    Stderr(Vec<u8>),
    /// Complete process-tree exit observation.
    Exited {
        /// Whether the reviewed harness exited successfully.
        success: bool,
    },
}

/// One safely launched local process session.
///
/// Implementations must own the complete process tree and synchronously
/// initiate forced tree termination when dropped before `Exited`. This drop
/// requirement is what protects stream cancellation, because Rust `Drop`
/// cannot await an asynchronous cleanup. `terminate` remains the bounded
/// explicit cleanup path for protocol errors and timeouts.
#[async_trait]
pub trait AiLocalHarnessProcess: Send {
    /// Writes the one bounded JSON-lines request frame exactly.
    ///
    /// The returned future may be dropped before it completes. That happens
    /// when the frame carries resolved entity-reference data and the
    /// registration's freshness bound passes during the write. The driver
    /// then drops the process without calling [`Self::terminate`] or
    /// [`Self::close_stdin`]. From the moment the future is dropped, no byte
    /// of the frame that the harness has not yet received may reach it: the
    /// implementation must discard anything it buffered, must not flush it
    /// from `Drop` or from any later call, and its `Drop` must kill the
    /// process tree without a graceful close.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive transport error when the complete frame was not
    /// accepted. Partial delivery must be treated as failure.
    async fn write_stdin(&mut self, bytes: &[u8]) -> Result<(), AiLocalHarnessProcessError>;

    /// Closes stdin after the single request frame.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive transport error when EOF could not be delivered.
    async fn close_stdin(&mut self) -> Result<(), AiLocalHarnessProcessError>;

    /// Returns the next stdout/stderr/exit observation.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive transport error when bounded output or a proven
    /// exit observation cannot be obtained.
    async fn next_output(
        &mut self,
    ) -> Result<AiLocalHarnessProcessOutput, AiLocalHarnessProcessError>;

    /// Terminates the complete process tree. Implementations should first use
    /// a supported protocol close only when it stays within the supplied host
    /// sandbox policy, then force termination. Termination must never deliver
    /// input the harness has not yet received: bytes buffered from an
    /// incomplete [`Self::write_stdin`] are discarded, not flushed.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive cancellation error when termination could not
    /// be confirmed within the launcher's own hard boundary. Drop must still
    /// synchronously initiate forced process-tree termination.
    async fn terminate(&mut self) -> Result<(), AiLocalHarnessProcessError>;
}

/// Trusted deployment seam that applies an immutable process registration.
///
/// The launcher must verify the executable digest and open/execute the same
/// image atomically, use direct exec without a shell, pass only the fixed
/// arguments, clear the complete inherited environment, supply no stdin/TTY
/// except the returned mediated pipe, deny network and filesystem authority
/// beyond the named sandbox, enforce memory/CPU/wall/output/process-tree
/// limits, and arrange kill-on-drop descendant cleanup. It must never infer
/// extra authority from the initiating user or request payload.
#[async_trait]
pub trait AiLocalHarnessProcessLauncher: Send + Sync {
    /// Launches the exact reviewed registration.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error when digest verification, sandbox setup,
    /// direct execution, pipe setup, or process-tree ownership cannot be
    /// established. Cancellation of this future must not leak a partially
    /// created process.
    async fn launch(
        &self,
        registration: Arc<AiLocalHarnessRegistration>,
    ) -> Result<Box<dyn AiLocalHarnessProcess>, AiLocalHarnessProcessError>;
}

pub(super) async fn timeout_until<T>(
    deadline: tokio::time::Instant,
    future: impl std::future::Future<Output = Result<T, AiLocalHarnessProcessError>>,
) -> Result<T, AiLocalHarnessProcessError> {
    let remaining = deadline
        .checked_duration_since(tokio::time::Instant::now())
        .ok_or(AiLocalHarnessProcessError::Cancelled)?;
    tokio::time::timeout(remaining, future)
        .await
        .map_err(|_| AiLocalHarnessProcessError::Cancelled)?
}

pub(super) async fn stop_process(process: &mut dyn AiLocalHarnessProcess, timeout: Duration) {
    let _ = tokio::time::timeout(timeout, process.terminate()).await;
}

pub(super) fn map_process_error(error: AiLocalHarnessProcessError) -> ProviderError {
    match error {
        AiLocalHarnessProcessError::Unavailable | AiLocalHarnessProcessError::OutputFailed => {
            ProviderError::Unavailable
        }
        AiLocalHarnessProcessError::InputFailed => ProviderError::Rejected,
        AiLocalHarnessProcessError::Cancelled => ProviderError::Cancelled,
    }
}
