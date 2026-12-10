use std::pin::Pin;

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use futures::Stream;
use thiserror::Error;

use crate::{ToolGraphqlRequest, ToolGraphqlResponse};

use super::event::{AiReplayableSubscriptionEvent, AiSubscriptionReplayPosition};

/// One replay-then-live source item.
#[derive(Clone, Debug, PartialEq)]
pub enum AiReplayableSubscriptionSourceItem {
    /// One event and its atomic next replay position.
    Event(AiReplayableSubscriptionEvent),
    /// Retention removed required history. The durable run must enter the
    /// canonical recovery-required state and never skip to live delivery.
    ResetRequired,
}

/// Type-erased bounded replay-then-live source stream.
pub type AiReplayableSubscriptionStream = Pin<
    Box<
        dyn Stream<Item = Result<AiReplayableSubscriptionSourceItem, AiSubscriptionSourceError>>
            + Send,
    >,
>;

/// Exact source-open request compiled and owned by the server.
#[derive(Clone, Debug)]
pub struct AiReplayableSubscriptionOpenRequest {
    request: ToolGraphqlRequest,
    position: AiSubscriptionReplayPosition,
}

impl AiReplayableSubscriptionOpenRequest {
    pub(crate) fn new(request: ToolGraphqlRequest, position: AiSubscriptionReplayPosition) -> Self {
        Self { request, position }
    }

    /// Exact server-authored subscription operation and typed variables.
    pub fn request(&self) -> &ToolGraphqlRequest {
        &self.request
    }

    /// Exact protected replay position from which replay must begin.
    pub fn position(&self) -> &AiSubscriptionReplayPosition {
        &self.position
    }
}

/// Authenticated replay-then-live source owned by a deployment integration.
///
/// The worker supplies a freshly resolved principal at capture/open and again
/// for every event. `authorize_event` must reapply the ordinary subscription,
/// tenant, row and field policies and return only the exact compiled
/// projection. A source event is never authority by itself.
#[async_trait]
pub trait AiReplayableSubscriptionSource: Send + Sync {
    /// Captures a cursor/watermark before the run releases its coordinator
    /// lease, closing the replay-to-live gap.
    async fn capture_position(
        &self,
        principal: &ResolvedPrincipal,
        request: &ToolGraphqlRequest,
    ) -> Result<AiSubscriptionReplayPosition, AiSubscriptionSourceError>;

    /// Opens replay from the exact captured/last committed position and then
    /// follows live delivery. The stream must emit `ResetRequired` for a
    /// retention gap rather than silently skipping history.
    async fn open(
        &self,
        principal: &ResolvedPrincipal,
        request: AiReplayableSubscriptionOpenRequest,
    ) -> Result<AiReplayableSubscriptionStream, AiSubscriptionSourceError>;

    /// Rechecks current ordinary subscription/row/field authority for one
    /// event and returns the exact compiled projected response.
    async fn authorize_event(
        &self,
        principal: &ResolvedPrincipal,
        request: &ToolGraphqlRequest,
        event: &AiReplayableSubscriptionEvent,
    ) -> Result<ToolGraphqlResponse, AiSubscriptionSourceError>;
}

/// Safe replay-source failure classification.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionSourceError {
    /// Current principal, tenant, session, subscription, row or field access
    /// was denied/revoked.
    #[error("subscription source authorization failed")]
    Authorization,
    /// Required history is no longer retained.
    #[error("subscription source replay reset is required")]
    ResetRequired,
    /// Cursor or watermark shape/fingerprint is invalid.
    #[error("subscription replay position is invalid")]
    InvalidPosition,
    /// Event identity or payload is malformed.
    #[error("subscription source event is invalid")]
    InvalidEvent,
    /// A deployment/event bound was exceeded.
    #[error("subscription source limit was exceeded")]
    LimitExceeded,
    /// Source transport failed without a safe event adoption.
    #[error("subscription source is unavailable")]
    Unavailable,
}
