//! Deployment-owned bounded wire transport trait and one-way resolved-write fence.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use tokio::sync::Mutex;

use super::process::rejected;
use crate::ProviderError;

/// Deployment-owned bounded newline transport. No protocol logic or tool
/// execution belongs here. Never log frames or stderr. Both methods must be
/// cancellation-safe; writes must serialize concurrent cancellation frames.
///
/// A `write_frame` future may be dropped before it completes. When the frame
/// carried resolved entity-reference data and its freshness bound passed
/// during the write, the wire process never calls this transport's
/// `write_frame` again and the provider kills the process tree. From the
/// moment the future is dropped, no byte of that frame that the process has
/// not yet received may reach it: the implementation must discard what it
/// buffered and must not flush it later, from `Drop` or otherwise.
#[async_trait]
pub trait AiGrokAcpWireTransport: Send + Sync {
    /// Writes one complete newline-terminated frame with a bounded deadline.
    ///
    /// # Errors
    /// Returns a sanitized error for timeout, process exit or write failure.
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError>;
    /// Reads one newline-terminated frame, limiting allocation to 16 MiB before
    /// reading it. EOF, partial lines and discarded-stderr overflow fail closed.
    ///
    /// # Errors
    /// Rejects timeouts, incomplete/oversized lines and transport failures.
    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError>;
}

/// The process's transport behind a one-way write fence.
///
/// Every frame the wire process writes passes through here, one at a time.
/// When a write that carries resolved entity-reference data is stopped
/// before it completes, the fence is poisoned and every later write is
/// refused, including `session/cancel` and session deletion: the transport
/// may hold part of that frame, and another write could push the remainder
/// through. A poisoned process can only be killed.
pub(super) struct FencedTransport {
    inner: Arc<dyn AiGrokAcpWireTransport>,
    writer: Mutex<()>,
    poisoned: AtomicBool,
}

/// Poisons the fence if the transport write it guards began and did not run
/// to completion.
struct PoisonUnlessComplete<'a> {
    fence: &'a FencedTransport,
    /// Set when the transport write is first polled. Until then the
    /// transport has been given nothing and there is nothing to fence.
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
    pub(super) fn new(inner: Arc<dyn AiGrokAcpWireTransport>) -> Self {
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

    /// Writes a frame that carries resolved data, under the freshness
    /// `deadline` of its dispatch.
    ///
    /// The order matters. The writer lock is taken first, however long that
    /// waits, and the fence is checked for poison. Only then, with the lock
    /// held, does the shared start check run around the transport write
    /// itself: the deadline is compared with the clock immediately before the
    /// transport is first polled, so a write that queued for the lock past
    /// its deadline is reported as [`ResolvedWrite::NotStarted`] and the
    /// caller sends the marker frame. "Began" therefore means the transport
    /// write was polled while this call held the lock.
    ///
    /// Once the transport write has been polled, anything other than its
    /// successful completion poisons the fence before the lock is released:
    /// expiry of the deadline, a transport error, or this future being
    /// dropped. No queued write can then follow the partial frame.
    ///
    /// [`ResolvedWrite::NotStarted`]: crate::entity_references::ResolvedWrite::NotStarted
    pub(super) async fn write_resolved_frame(
        &self,
        frame: Vec<u8>,
        deadline: std::time::Instant,
    ) -> crate::entity_references::ResolvedWrite<Result<(), ProviderError>> {
        use crate::entity_references::ResolvedWrite;
        let _writer = self.writer.lock().await;
        if self.is_poisoned() {
            return ResolvedWrite::Completed(Err(rejected()));
        }
        // Declared after the lock guard, so it is dropped, and poisons,
        // first.
        let guard = PoisonUnlessComplete {
            fence: self,
            began: AtomicBool::new(false),
            complete: AtomicBool::new(false),
        };
        let mut write = std::pin::pin!(self.inner.write_frame(frame));
        // The helper polls this only after its own start check passed, so
        // the guard is armed exactly when the transport is first polled.
        let transport_write = std::future::poll_fn(|context| {
            guard.began.store(true, Ordering::SeqCst);
            write.as_mut().poll(context)
        });
        let outcome =
            crate::entity_references::write_resolved_before(deadline, transport_write).await;
        // A write the transport reported as failed may be partial too, so
        // only success disarms the guard.
        if matches!(outcome, ResolvedWrite::Completed(Ok(()))) {
            guard.complete.store(true, Ordering::SeqCst);
        }
        outcome
    }
}

#[async_trait]
impl AiGrokAcpWireTransport for FencedTransport {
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
