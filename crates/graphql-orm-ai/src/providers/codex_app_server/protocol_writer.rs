//! Exclusive outbound frame writer that poisons itself on failure.

use std::sync::atomic::Ordering;

use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, oneshot};

use super::process::{AiCodexAppServerLaunchedProcess, provider_timeout_error};
use crate::ProviderError;
use crate::entity_references::{ResolvedWrite, write_resolved_before};

/// Exclusive outbound writer for one launched Codex app-server process.
///
/// Use it for all frames, including initialization, interruption and
/// shutdown. The transport must discard buffered bytes on drop and on forced
/// process termination. The writer never returns a resolved frame to the
/// host, and refuses every write after a failed or cancelled transport write.
pub struct AiCodexAppServerWriter<W> {
    pub(super) state: Mutex<CodexWriterState<W>>,
}

pub(super) struct CodexWriterState<W> {
    pub(super) writer: W,
    pub(super) poisoned: bool,
}

#[cfg(test)]
type BeforeCodexTurnWrite = Box<dyn FnOnce() -> Option<oneshot::Sender<()>>>;

#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_CODEX_TURN_WRITE: std::cell::RefCell<Option<BeforeCodexTurnWrite>> =
        const { std::cell::RefCell::new(None) };
}

struct CodexWriteGuard<'a> {
    poisoned: &'a mut bool,
    process: Option<&'a AiCodexAppServerLaunchedProcess>,
    armed: bool,
}

impl Drop for CodexWriteGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            *self.poisoned = true;
            if let Some(process) = self.process {
                process.force_kill();
            }
        }
    }
}

impl<W: AsyncWrite + Unpin + Send> AiCodexAppServerWriter<W> {
    /// Takes exclusive ownership of the process transport.
    pub fn new(writer: W) -> Self {
        Self {
            state: Mutex::new(CodexWriterState {
                writer,
                poisoned: false,
            }),
        }
    }

    /// Writes and flushes one content-free or marker-only actor frame.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error if the writer is poisoned or I/O fails.
    pub async fn write_frame(&self, frame: &[u8]) -> Result<(), ProviderError> {
        self.state.lock().await.write_frame(frame).await
    }
}

impl<W: AsyncWrite + Unpin> CodexWriterState<W> {
    pub(super) async fn write_frame(&mut self, frame: &[u8]) -> Result<(), ProviderError> {
        self.write_guarded_frame(frame, None).await
    }

    async fn write_guarded_frame(
        &mut self,
        frame: &[u8],
        process: Option<&AiCodexAppServerLaunchedProcess>,
    ) -> Result<(), ProviderError> {
        if self.poisoned {
            return Err(ProviderError::Rejected);
        }
        let mut guard = CodexWriteGuard {
            poisoned: &mut self.poisoned,
            process,
            armed: true,
        };
        write_codex_frame(&mut self.writer, frame).await?;
        // If the kill raced an I/O poll that completed the flush, keep the
        // writer poisoned and leave the actor unregistered.
        if process.is_some_and(|process| process.kill_requested.load(Ordering::Acquire)) {
            return Err(ProviderError::Rejected);
        }
        guard.armed = false;
        Ok(())
    }

    pub(super) async fn write_scoped_turn(
        &mut self,
        process: &AiCodexAppServerLaunchedProcess,
        ended: &mut oneshot::Receiver<()>,
        marker: &[u8],
        resolved: Option<(std::time::Instant, Vec<u8>)>,
    ) -> Result<(), ProviderError> {
        if let Some((deadline, frame)) = resolved {
            match write_resolved_before(deadline, self.write_scoped_frame(process, ended, &frame))
                .await
            {
                ResolvedWrite::Completed(result) => return result,
                ResolvedWrite::Abandoned => return Err(provider_timeout_error()),
                ResolvedWrite::NotStarted => {}
            }
        }
        self.write_scoped_frame(process, ended, marker).await
    }

    async fn write_scoped_frame(
        &mut self,
        process: &AiCodexAppServerLaunchedProcess,
        ended: &mut oneshot::Receiver<()>,
        frame: &[u8],
    ) -> Result<(), ProviderError> {
        let write = self.write_guarded_frame(frame, Some(process));
        tokio::pin!(write);
        tokio::select! {
            biased;
            _ = ended => Err(ProviderError::Rejected),
            result = std::future::poll_fn(|cx| {
                if process.kill_requested.load(Ordering::Acquire) {
                    return std::task::Poll::Ready(Err(ProviderError::Rejected));
                }
                write.as_mut().poll(cx)
            }) => result,
        }
    }
}

async fn write_codex_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
) -> Result<(), ProviderError> {
    writer
        .write_all(frame)
        .await
        .map_err(|_| ProviderError::Rejected)?;
    writer.flush().await.map_err(|_| ProviderError::Rejected)
}
