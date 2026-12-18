//! Deployment-owned bounded wire transport trait and forwarding adapter to the
//! shared internal ACP one-way resolved-write fence.

use std::sync::Arc;

use async_trait::async_trait;

use crate::ProviderError;
use crate::providers::acp::{AcpWireTransport, FencedTransport as SharedFencedTransport};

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

/// Forwarding adapter bridging the public Grok wire transport trait into the
/// shared internal [`AcpWireTransport`].
struct GrokTransportAdapter(Arc<dyn AiGrokAcpWireTransport>);

#[async_trait]
impl AcpWireTransport for GrokTransportAdapter {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        self.0.write_frame(frame).await
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.0.read_frame().await
    }
}

/// Grok-facing wrapper around the shared internal ACP [`SharedFencedTransport`].
pub(super) struct FencedTransport(SharedFencedTransport);

impl FencedTransport {
    pub(super) fn new(inner: Arc<dyn AiGrokAcpWireTransport>) -> Self {
        Self(SharedFencedTransport::new(Arc::new(GrokTransportAdapter(
            inner,
        ))))
    }

    pub(super) fn poison(&self) {
        self.0.poison();
    }

    #[cfg(test)]
    pub(super) fn is_poisoned(&self) -> bool {
        self.0.is_poisoned()
    }

    pub(super) async fn write_resolved_frame(
        &self,
        frame: Vec<u8>,
        deadline: std::time::Instant,
    ) -> crate::entity_references::ResolvedWrite<Result<(), ProviderError>> {
        self.0.write_resolved_frame(frame, deadline).await
    }
}

#[async_trait]
impl AiGrokAcpWireTransport for FencedTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        self.0.write_fenced(frame).await
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.0.read_fenced().await
    }
}
