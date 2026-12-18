//! Shared bounded ACP wire transport contract and one-way resolved-write fence.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use tokio::sync::Mutex;

use super::framing::rejected;
use crate::ProviderError;

/// Internal bounded newline-framed ACP transport.
///
/// Both methods must be cancellation-safe; writes are serialized through
/// [`FencedTransport`]. Never log raw frames or stderr.
#[async_trait]
pub(in crate::providers) trait AcpWireTransport: Send + Sync {
    /// Writes one complete newline-terminated frame with a bounded deadline.
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError>;

    /// Reads one complete newline-terminated frame, bounding allocation before
    /// reading.
    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError>;
}

/// One-way write fence serializing every outbound ACP frame.
///
/// When a write carrying resolved entity-reference data is interrupted,
/// expires, or fails after transport polling began, the fence is permanently
/// poisoned and every subsequent write is refused (including `session/cancel`,
/// `session/close`, and session deletion): the transport may hold a partial
/// frame and only killing the process group is safe.
pub(in crate::providers) struct FencedTransport {
    inner: Arc<dyn AcpWireTransport>,
    writer: Mutex<()>,
    poisoned: AtomicBool,
}

/// Drop guard that poisons [`FencedTransport`] if a polled write does not
/// complete cleanly.
struct PoisonUnlessComplete<'a> {
    fence: &'a FencedTransport,
    /// Set immediately when the inner transport write future is first polled.
    began: AtomicBool,
    /// Set only when the inner transport write returns `Ok(())`.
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
    pub(in crate::providers) fn new(inner: Arc<dyn AcpWireTransport>) -> Self {
        Self {
            inner,
            writer: Mutex::new(()),
            poisoned: AtomicBool::new(false),
        }
    }

    pub(in crate::providers) fn poison(&self) {
        self.poisoned.store(true, Ordering::SeqCst);
    }

    pub(in crate::providers) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::SeqCst)
    }

    /// Writes a frame carrying resolved entity-reference data under `deadline`.
    ///
    /// Acquires the writer lock first, checks poison, and then runs the
    /// freshness check immediately before polling the transport write. Once
    /// polled, any outcome other than `Ok(())` poisons the fence before the
    /// writer lock is released.
    pub(in crate::providers) async fn write_resolved_frame(
        &self,
        frame: Vec<u8>,
        deadline: std::time::Instant,
    ) -> crate::entity_references::ResolvedWrite<Result<(), ProviderError>> {
        use crate::entity_references::ResolvedWrite;
        let _writer = self.writer.lock().await;
        if self.is_poisoned() {
            return ResolvedWrite::Completed(Err(rejected()));
        }
        // Declared after `_writer` so drop runs and poisons before the lock releases.
        let guard = PoisonUnlessComplete {
            fence: self,
            began: AtomicBool::new(false),
            complete: AtomicBool::new(false),
        };
        let mut write = std::pin::pin!(self.inner.write_frame(frame));
        let transport_write = std::future::poll_fn(|context| {
            guard.began.store(true, Ordering::SeqCst);
            write.as_mut().poll(context)
        });
        let outcome =
            crate::entity_references::write_resolved_before(deadline, transport_write).await;
        if matches!(outcome, ResolvedWrite::Completed(Ok(()))) {
            guard.complete.store(true, Ordering::SeqCst);
        }
        outcome
    }

    /// Writes a normal serialized frame through the fence.
    ///
    /// If the inner write fails or is dropped after being polled, the fence is
    /// poisoned so no partial bytes can be followed by another frame.
    pub(in crate::providers) async fn write_fenced(
        &self,
        frame: Vec<u8>,
    ) -> Result<(), ProviderError> {
        let _writer = self.writer.lock().await;
        if self.is_poisoned() {
            return Err(rejected());
        }
        let guard = PoisonUnlessComplete {
            fence: self,
            began: AtomicBool::new(false),
            complete: AtomicBool::new(false),
        };
        let mut write = std::pin::pin!(self.inner.write_frame(frame));
        let result = std::future::poll_fn(|context| {
            guard.began.store(true, Ordering::SeqCst);
            write.as_mut().poll(context)
        })
        .await;
        if result.is_ok() {
            guard.complete.store(true, Ordering::SeqCst);
        }
        result
    }

    /// Reads one frame from the underlying transport.
    pub(in crate::providers) async fn read_fenced(&self) -> Result<Vec<u8>, ProviderError> {
        self.inner.read_frame().await
    }
}

#[async_trait]
impl AcpWireTransport for FencedTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        self.write_fenced(frame).await
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.read_fenced().await
    }
}
