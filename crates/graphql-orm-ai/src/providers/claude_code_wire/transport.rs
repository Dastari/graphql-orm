//! Deployment-owned bounded NDJSON wire transport trait and one-way
//! resolved-write fence.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::ProviderError;
use crate::providers::claude_code::rejected;

/// Deployment-owned bounded newline-delimited JSON transport for the `claude`
/// CLI stdio streams.
///
/// No protocol logic or tool execution belongs here. Never log frames or
/// stderr. Both methods must be cancellation-safe; writes must serialize
/// concurrent `interrupt` frames.
///
/// A `write_frame` future may be dropped before it completes. When the frame
/// carried resolved entity-reference data and its freshness bound passed
/// during the write, the wire process never calls this transport's
/// `write_frame` again (not even for `interrupt`) and the provider kills the
/// process tree. From the moment the future is dropped, no buffered byte of
/// that frame may reach the child process: implementations must discard
/// buffered bytes and must not flush them later, from `Drop` or otherwise.
#[async_trait]
pub trait AiClaudeCodeWireTransport: Send + Sync {
    /// Writes one complete newline-terminated frame with a bounded deadline.
    ///
    /// # Errors
    ///
    /// Returns a sanitized error for timeout, process exit, or write failure.
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError>;

    /// Reads one newline-terminated frame, limiting allocation to 16 MiB
    /// before reading it. EOF, partial lines, and discarded-stderr overflow
    /// fail closed.
    ///
    /// # Errors
    ///
    /// Rejects timeouts, incomplete/oversized lines, and transport failures.
    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError>;
}

/// The process's transport behind a one-way write fence.
///
/// Every frame the wire process writes passes through here, one at a time.
/// When a write carrying resolved entity-reference data is stopped or fails
/// after polling began, the fence is permanently poisoned and every later
/// write is refused, **including `interrupt`**, because the transport may hold
/// part of that frame. A poisoned process can only be killed.
pub(super) struct FencedTransport {
    inner: Arc<dyn AiClaudeCodeWireTransport>,
    writer: Mutex<()>,
    poisoned: AtomicBool,
}

struct PoisonUnlessComplete<'a> {
    fence: &'a FencedTransport,
    began: AtomicBool,
    complete: AtomicBool,
}

impl Drop for PoisonUnlessComplete<'_> {
    fn drop(&mut self) {
        if self.began.load(Ordering::SeqCst) && !self.complete.load(Ordering::SeqCst) {
            self.fence.poison();
        }
    }
}

impl FencedTransport {
    pub(super) fn new(inner: Arc<dyn AiClaudeCodeWireTransport>) -> Self {
        Self {
            inner,
            writer: Mutex::new(()),
            poisoned: AtomicBool::new(false),
        }
    }

    pub(super) fn poison(&self) {
        self.poisoned.store(true, Ordering::SeqCst);
    }

    pub(super) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::SeqCst)
    }

    /// Writes a frame carrying resolved entity-reference data under `deadline`.
    ///
    /// Takes the writer lock first, checks poison, and only then runs the
    /// deadline start check immediately before polling `inner.write_frame`.
    /// Once polled, anything other than `Ok(())` completion permanently
    /// poisons the fence before the lock is released.
    pub(super) async fn write_resolved_frame(
        &self,
        frame: Vec<u8>,
        deadline: std::time::Instant,
        on_begin: impl FnOnce(),
    ) -> crate::entity_references::ResolvedWrite<Result<(), ProviderError>> {
        use crate::entity_references::ResolvedWrite;
        let _writer = self.writer.lock().await;
        if self.is_poisoned() {
            return ResolvedWrite::Completed(Err(rejected()));
        }
        let guard = PoisonUnlessComplete {
            fence: self,
            began: AtomicBool::new(false),
            complete: AtomicBool::new(false),
        };
        let mut on_begin = Some(on_begin);
        let mut write = std::pin::pin!(self.inner.write_frame(frame));
        let transport_write = std::future::poll_fn(|context| {
            if !guard.began.swap(true, Ordering::SeqCst)
                && let Some(notify) = on_begin.take()
            {
                notify();
            }
            write.as_mut().poll(context)
        });
        let outcome =
            crate::entity_references::write_resolved_before(deadline, transport_write).await;
        if matches!(outcome, ResolvedWrite::Completed(Ok(()))) {
            // Re-check the freshness deadline under the writer lock before
            // disarming the poison guard: a single blocking poll that crossed
            // the deadline before returning `Poll::Ready(Ok(()))` must still
            // be classified as abandoned and poison the fence.
            // Reads the clock the write's own timer uses.
            if tokio::time::Instant::now().into_std() >= deadline {
                return ResolvedWrite::Abandoned;
            }
            guard.complete.store(true, Ordering::SeqCst);
        }
        outcome
    }
}

#[async_trait]
impl AiClaudeCodeWireTransport for FencedTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let _writer = self.writer.lock().await;
        if self.is_poisoned() {
            return Err(rejected());
        }
        self.inner.write_frame(frame).await
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.inner.read_frame().await
    }
}
