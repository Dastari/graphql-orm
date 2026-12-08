use std::fmt;

use async_trait::async_trait;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AiScope, AiSessionId, ProviderError};

use super::{AiProviderSessionCursor, AiProviderSessionDescriptor};

/// Fenced cleanup claim containing no opened provider cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderSessionCleanupClaim {
    pub(crate) binding_id: Uuid,
    pub(crate) session_id: AiSessionId,
    pub(crate) scope: AiScope,
    pub(crate) descriptor: AiProviderSessionDescriptor,
    pub(crate) cleanup_worker_id: String,
    pub(crate) cleanup_generation: i64,
    pub(crate) cleanup_expires_at: OffsetDateTime,
    pub(crate) row_version: i64,
}

impl AiProviderSessionCleanupClaim {
    /// Binding selected for cleanup.
    pub const fn binding_id(&self) -> Uuid {
        self.binding_id
    }

    /// Owning session.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Owning application scope.
    pub const fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact provider/runtime descriptor.
    pub const fn descriptor(&self) -> &AiProviderSessionDescriptor {
        &self.descriptor
    }

    /// Cleanup worker owner.
    pub fn cleanup_worker_id(&self) -> &str {
        &self.cleanup_worker_id
    }

    /// Monotonic cleanup generation.
    pub const fn cleanup_generation(&self) -> i64 {
        self.cleanup_generation
    }

    /// Cleanup lease expiry.
    pub const fn cleanup_expires_at(&self) -> OffsetDateTime {
        self.cleanup_expires_at
    }
}

/// Exact deletion request passed only to a registered provider adapter.
pub struct AiProviderSessionDeletionRequest {
    claim: AiProviderSessionCleanupClaim,
    cursor: AiProviderSessionCursor,
}

impl AiProviderSessionDeletionRequest {
    pub(crate) fn new(
        claim: AiProviderSessionCleanupClaim,
        cursor: AiProviderSessionCursor,
    ) -> Self {
        Self { claim, cursor }
    }

    /// Exact cleanup claim.
    pub const fn claim(&self) -> &AiProviderSessionCleanupClaim {
        &self.claim
    }

    /// Opaque provider cursor.
    pub const fn cursor(&self) -> &AiProviderSessionCursor {
        &self.cursor
    }
}

impl fmt::Debug for AiProviderSessionDeletionRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiProviderSessionDeletionRequest")
            .field("claim", &self.claim)
            .field("cursor", &self.cursor)
            .finish()
    }
}

/// Provider adapter proof that the exact retained session is absent.
///
/// The trusted adapter may return this value only after a deletion request or
/// an authoritative provider lookup proves absence. Expiry alone is not
/// absence unless the immutable provider contract defines and verifies it as
/// such.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderSessionAbsenceProof {
    binding_id: Uuid,
    cursor_fingerprint: String,
    observed_at: OffsetDateTime,
}

impl AiProviderSessionAbsenceProof {
    /// Creates an authoritative provider-absence observation for the exact
    /// deletion request handled by a trusted provider adapter.
    pub fn for_request(
        request: &AiProviderSessionDeletionRequest,
        observed_at: OffsetDateTime,
    ) -> Self {
        Self {
            binding_id: request.claim.binding_id,
            cursor_fingerprint: request.cursor.fingerprint(),
            observed_at,
        }
    }

    /// Trusted observation timestamp.
    pub const fn observed_at(&self) -> OffsetDateTime {
        self.observed_at
    }

    pub(crate) const fn binding_id(&self) -> Uuid {
        self.binding_id
    }

    pub(crate) fn cursor_fingerprint(&self) -> &str {
        &self.cursor_fingerprint
    }
}

/// Provider-specific exact deletion/absence boundary.
///
/// Implementations receive no principal credential, application delegated
/// authority, GraphQL target, shell, filesystem, browser, or arbitrary URL.
#[async_trait]
pub trait AiProviderSessionDeletionService: Send + Sync {
    /// Deletes the exact provider session or authoritatively proves it absent.
    async fn delete_or_confirm_absent(
        &self,
        request: &AiProviderSessionDeletionRequest,
    ) -> Result<AiProviderSessionAbsenceProof, ProviderError>;
}
