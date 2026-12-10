//! Subscription service configuration, builders, and trait entrypoint.

use std::sync::Arc;
use std::time::Duration;

use agql_auth::CurrentPrincipalResolver;
use async_trait::async_trait;

use crate::{
    AiError, AiSessionEventStream, AiSessionId, AiSubscriptionService, OrmAiSessionService,
};

/// Durable subscription service. Broadcast events are commit-only wakeup hints;
/// every client item is re-read from protected durable storage.
///
/// Opening a stream refuses a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`]: the stream refreshes its principal
/// through the resolver, which would yield the full user behind it.
pub struct OrmAiSubscriptionService {
    pub(super) sessions: Arc<OrmAiSessionService>,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) reauthorization_interval: Duration,
    pub(super) reauthorization_grace: Duration,
    pub(super) replay_check_interval: Duration,
    pub(super) replay_page_size: i64,
}

impl OrmAiSubscriptionService {
    /// Creates a service with a 30-second reauthorization interval, a
    /// 2-minute reauthorization grace window, a 10-second durable replay
    /// fallback check, and bounded 100-event replay pages.
    pub fn new(
        sessions: Arc<OrmAiSessionService>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
    ) -> Self {
        Self {
            sessions,
            principal_resolver: principal_resolver.into(),
            reauthorization_interval: Duration::from_secs(30),
            reauthorization_grace: Duration::from_secs(120),
            replay_check_interval: Duration::from_secs(10),
            replay_page_size: 100,
        }
    }

    /// Overrides the reauthorization interval. Zero is rejected when opening
    /// a stream.
    #[must_use]
    pub fn with_reauthorization_interval(mut self, interval: Duration) -> Self {
        self.reauthorization_interval = interval;
        self
    }

    /// Overrides how long an unavailable authorization dependency may be
    /// tolerated before the stream closes.
    ///
    /// An authoritative denial is never subject to this window. Zero disables
    /// the grace period and restores fail-on-first-failure behavior. Values
    /// above 120 seconds are clamped to that ceiling.
    #[must_use]
    pub fn with_reauthorization_grace(mut self, grace: Duration) -> Self {
        self.reauthorization_grace = grace.min(Duration::from_secs(120));
        self
    }

    /// Overrides the durable replay fallback interval. Zero is rejected when a
    /// stream opens.
    ///
    /// This bounded head-sequence read is the delivery path that does not
    /// depend on the process-local wakeup channel.
    #[must_use]
    pub fn with_replay_check_interval(mut self, interval: Duration) -> Self {
        self.replay_check_interval = interval;
        self
    }

    /// Overrides the durable replay page size, bounded to 1..=500 when a stream
    /// opens.
    #[must_use]
    pub fn with_replay_page_size(mut self, page_size: i64) -> Self {
        self.replay_page_size = page_size;
        self
    }
}

#[async_trait]
impl AiSubscriptionService for OrmAiSubscriptionService {
    async fn session_events(
        &self,
        principal: agql_auth::AuthPrincipal,
        session_id: AiSessionId,
        after_sequence: i64,
    ) -> Result<AiSessionEventStream, AiError> {
        self.open_session_events(principal, session_id, after_sequence)
            .await
    }
}
