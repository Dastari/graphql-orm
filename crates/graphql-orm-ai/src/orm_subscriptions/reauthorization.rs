//! Periodic stream reauthorization, transient failure classification, and jittered backoff.

use std::time::Duration;

use agql_auth::{AuthError, AuthPrincipal, PrincipalReference};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;

use crate::{
    AiError, AiSessionId, AiSessionService, AiSessionStreamClose, OrmAiSessionService,
    principal_projection::AiCurrentPrincipalResolver,
};

/// Classification of one reauthorization failure.
///
/// The default is deny: only a dependency that is explicitly unavailable is
/// worth waiting for. Every other class, including one this crate does not
/// recognize, ends the stream immediately.
fn is_transient_authorization_failure(error: &AuthError) -> bool {
    matches!(
        error,
        AuthError::AuthServiceUnavailable
            | AuthError::Store(_)
            | AuthError::AuthThrottled { .. }
            | AuthError::AuthLocked { .. }
    )
}

/// Returns a bounded per-session jittered backoff.
///
/// The jitter is derived from the session ID rather than a random source so
/// that concurrent subscribers to *different* sessions desynchronize (which is
/// the point: a single authorization restart must not produce one synchronized
/// bootstrap storm) while one session's behavior stays reproducible in tests.
fn jittered_backoff(base: Duration, attempt: u32, session_id: Uuid) -> Duration {
    let scaled = base.saturating_mul(1_u32 << attempt.min(4));
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai-reauthorization-backoff-v1");
    hasher.update(session_id.as_bytes());
    hasher.update(attempt.to_be_bytes());
    let digest = hasher.finalize();
    // Map the digest into [0.5, 1.5) of the scaled delay.
    let fraction = u32::from(digest[0]) * 2 + 256;
    scaled
        .saturating_mul(fraction)
        .checked_div(512)
        .unwrap_or(scaled)
}

pub(super) enum ReauthorizationOutcome {
    Refreshed,
    RetryAt(Instant),
    Close {
        reason: AiSessionStreamClose,
        error: AiError,
    },
}

// Grace state for an unavailable authorization dependency.
pub(super) struct ReauthorizationGraceState {
    reauthorization_grace: Duration,
    replay_check_interval: Duration,
    deadline: Option<Instant>,
    attempt: u32,
}

impl ReauthorizationGraceState {
    pub(super) fn new(reauthorization_grace: Duration, replay_check_interval: Duration) -> Self {
        Self {
            reauthorization_grace,
            replay_check_interval,
            deadline: None,
            attempt: 0,
        }
    }

    pub(super) async fn reauthorize(
        &mut self,
        resolver: &AiCurrentPrincipalResolver,
        principal_reference: &PrincipalReference,
        current_principal: &mut AuthPrincipal,
        sessions: &OrmAiSessionService,
        session_id: AiSessionId,
    ) -> Result<ReauthorizationOutcome, AiError> {
        match crate::principal_projection::resolve_current_reference(resolver, principal_reference)
            .await
        {
            Ok(resolved) => {
                self.deadline = None;
                self.attempt = 0;
                if !crate::principal_projection::resolved_identity_matches(
                    &resolved,
                    principal_reference,
                ) {
                    return Ok(ReauthorizationOutcome::Close {
                        reason: AiSessionStreamClose::AuthorizationRevoked,
                        error: AiError::ReauthorizationFailed,
                    });
                }
                *current_principal = resolved.into_principal();
                if sessions
                    .session(current_principal, session_id)
                    .await?
                    .is_none()
                {
                    return Ok(ReauthorizationOutcome::Close {
                        reason: AiSessionStreamClose::AuthorizationRevoked,
                        error: AiError::Forbidden,
                    });
                }
                Ok(ReauthorizationOutcome::Refreshed)
            }
            Err(error) if is_transient_authorization_failure(&error) => {
                // A brief authorization restart must not drop
                // every open stream at once. Keep the existing
                // principal only until the bounded grace window
                // expires, and retry on a per-session jittered
                // schedule so recovery is not synchronized.
                let now = Instant::now();
                let deadline = *self
                    .deadline
                    .get_or_insert_with(|| now + self.reauthorization_grace);
                if self.reauthorization_grace.is_zero() || now >= deadline {
                    return Ok(ReauthorizationOutcome::Close {
                        reason: AiSessionStreamClose::ReauthorizationUnavailable,
                        error: AiError::ReauthorizationFailed,
                    });
                }
                let backoff =
                    jittered_backoff(self.replay_check_interval, self.attempt, session_id.0);
                self.attempt = self.attempt.saturating_add(1);
                let next = (now + backoff).min(deadline);
                Ok(ReauthorizationOutcome::RetryAt(next))
            }
            Err(_) => {
                // Authoritative denial, or a class this crate
                // does not recognize. Deny fast.
                Ok(ReauthorizationOutcome::Close {
                    reason: AiSessionStreamClose::AuthorizationRevoked,
                    error: AiError::ReauthorizationFailed,
                })
            }
        }
    }
}
