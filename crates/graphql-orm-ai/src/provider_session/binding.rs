use std::fmt;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AiError, AiScope, AiSessionId};

use super::{AiProviderSessionCursor, AiProviderSessionDescriptor, AiVerifiedNativeContinuation};

/// Input for binding an already-created empty provider session to a run.
///
/// The provider thread must contain no business content before this request
/// commits. This bounds the crash window between provider creation and durable
/// cursor persistence to an empty orphan. The initiating run may populate the
/// thread only after receiving the returned fenced claim.
pub struct AiProviderSessionBindRequest {
    descriptor: AiProviderSessionDescriptor,
    cursor: AiProviderSessionCursor,
    transcript_fingerprint: String,
    provider_expires_at: Option<OffsetDateTime>,
    installed_offering_fingerprint: Option<String>,
}

/// Host-planned durable provider-session identity for one provider turn.
///
/// The transcript fingerprint names the authoritative durable prefix before
/// the current input message. The provider executor uses this value only to
/// claim or create an exactly matching binding; it cannot widen provider,
/// tool, egress, or retention policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderSessionTurnPlan {
    descriptor: AiProviderSessionDescriptor,
    transcript_fingerprint: String,
    pub(crate) native_context: Option<(std::sync::Arc<AiVerifiedNativeContinuation>, String)>,
}

impl AiProviderSessionTurnPlan {
    /// Creates one exact provider-session turn binding.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] unless `transcript_fingerprint` is a
    /// canonical lowercase SHA-256 fingerprint of the authoritative durable
    /// message prefix before the current input.
    pub fn new(
        descriptor: AiProviderSessionDescriptor,
        transcript_fingerprint: impl Into<String>,
    ) -> Result<Self, AiError> {
        let plan = Self {
            descriptor,
            transcript_fingerprint: transcript_fingerprint.into(),
            native_context: None,
        };
        if !crate::valid_sha256(&plan.transcript_fingerprint) {
            return Err(AiError::InvalidInput(
                "invalid provider-session transcript fingerprint".to_owned(),
            ));
        }
        Ok(plan)
    }

    /// Exact immutable provider/runtime identity.
    pub fn descriptor(&self) -> &AiProviderSessionDescriptor {
        &self.descriptor
    }

    /// Canonical authoritative transcript prefix before current input.
    pub fn transcript_fingerprint(&self) -> &str {
        &self.transcript_fingerprint
    }
}

impl AiProviderSessionBindRequest {
    /// Creates a validated bind request for an empty provider session.
    ///
    /// `transcript_fingerprint` identifies the exact durable message prefix
    /// before the initiating user message; an empty prefix still uses a
    /// canonical SHA-256 rather than an empty string.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed transcript
    /// fingerprint.
    pub fn new(
        descriptor: AiProviderSessionDescriptor,
        cursor: AiProviderSessionCursor,
        transcript_fingerprint: impl Into<String>,
        provider_expires_at: Option<OffsetDateTime>,
    ) -> Result<Self, AiError> {
        let request = Self {
            descriptor,
            cursor,
            transcript_fingerprint: transcript_fingerprint.into(),
            provider_expires_at,
            installed_offering_fingerprint: None,
        };
        if !crate::valid_sha256(&request.transcript_fingerprint) {
            return Err(AiError::InvalidInput(
                "invalid provider-session transcript fingerprint".to_owned(),
            ));
        }
        Ok(request)
    }

    /// Exact provider/runtime descriptor.
    pub fn descriptor(&self) -> &AiProviderSessionDescriptor {
        &self.descriptor
    }

    /// Provider-declared expiry, when the protocol supplies one.
    pub const fn provider_expires_at(&self) -> Option<OffsetDateTime> {
        self.provider_expires_at
    }

    pub(crate) fn with_installed_offering(mut self, fingerprint: String) -> Result<Self, AiError> {
        if !crate::valid_sha256(&fingerprint) {
            return Err(AiError::Conflict);
        }
        self.installed_offering_fingerprint = Some(fingerprint);
        Ok(self)
    }

    pub(crate) fn into_parts(
        self,
    ) -> (
        AiProviderSessionDescriptor,
        AiProviderSessionCursor,
        String,
        Option<OffsetDateTime>,
        Option<String>,
    ) {
        (
            self.descriptor,
            self.cursor,
            self.transcript_fingerprint,
            self.provider_expires_at,
            self.installed_offering_fingerprint,
        )
    }
}

impl fmt::Debug for AiProviderSessionBindRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiProviderSessionBindRequest")
            .field("descriptor", &self.descriptor)
            .field("cursor", &self.cursor)
            .field("transcript_fingerprint", &self.transcript_fingerprint)
            .field("provider_expires_at", &self.provider_expires_at)
            .finish()
    }
}

/// Content-free view of one durable provider-session binding.
///
/// The opaque cursor and protection envelope are intentionally absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderSessionBindingView {
    pub(crate) binding_id: Uuid,
    pub(crate) session_id: AiSessionId,
    pub(crate) scope: AiScope,
    pub(crate) descriptor: AiProviderSessionDescriptor,
    pub(crate) state: AiProviderSessionState,
    pub(crate) through_message_sequence: i64,
    pub(crate) transcript_fingerprint: String,
    pub(crate) provider_expires_at: Option<OffsetDateTime>,
    pub(crate) idle_expires_at: OffsetDateTime,
    pub(crate) absolute_expires_at: OffsetDateTime,
    pub(crate) row_version: i64,
    pub(crate) installed_offering_fingerprint: Option<String>,
}

impl AiProviderSessionBindingView {
    /// Durable binding identity.
    pub const fn binding_id(&self) -> Uuid {
        self.binding_id
    }

    /// Exact owning AI session.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Exact application scope.
    pub const fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact provider/runtime descriptor.
    pub const fn descriptor(&self) -> &AiProviderSessionDescriptor {
        &self.descriptor
    }

    /// Durable lifecycle state.
    pub const fn state(&self) -> AiProviderSessionState {
        self.state
    }

    /// Inclusive durable message prefix represented by provider state.
    pub const fn through_message_sequence(&self) -> i64 {
        self.through_message_sequence
    }

    /// Canonical fingerprint of that durable transcript prefix.
    pub fn transcript_fingerprint(&self) -> &str {
        &self.transcript_fingerprint
    }

    /// Provider-declared expiry, when known.
    pub const fn provider_expires_at(&self) -> Option<OffsetDateTime> {
        self.provider_expires_at
    }

    /// Deployment-owned idle expiry.
    pub const fn idle_expires_at(&self) -> OffsetDateTime {
        self.idle_expires_at
    }

    /// Deployment-owned absolute expiry.
    pub const fn absolute_expires_at(&self) -> OffsetDateTime {
        self.absolute_expires_at
    }

    /// Monotonic compare-and-set version of the durable binding.
    pub const fn row_version(&self) -> i64 {
        self.row_version
    }
}

/// Closed durable provider-session lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiProviderSessionState {
    /// Available for one exact future run claim.
    Active,
    /// Held by one exact run/attempt/generation.
    Claimed,
    /// Exact completed provider continuation is parked while a durable
    /// approval or subscription wait owns coordinator progress.
    ParkedWait,
    /// Never reusable; exact provider deletion is required.
    CleanupRequired,
    /// Held by one cleanup worker.
    CleanupInProgress,
    /// Exact deletion is waiting for bounded retry.
    CleanupBackoff,
    /// Provider absence was confirmed and the cursor was cleared; only the
    /// crate-issued rebind lifecycle may replace this tombstone.
    Deleted,
    /// Restored provider state that must never resume automatically.
    RestoreQuarantined,
    /// Automatic cleanup exhausted its attempt budget. The protected cursor
    /// remains retained; operator investigation is required and reuse is denied.
    CleanupExhausted,
}

impl AiProviderSessionState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Claimed => "claimed",
            Self::ParkedWait => "parked_wait",
            Self::CleanupRequired => "cleanup_required",
            Self::CleanupInProgress => "cleanup_in_progress",
            Self::CleanupBackoff => "cleanup_backoff",
            Self::CleanupExhausted => "cleanup_exhausted",
            Self::Deleted => "deleted",
            Self::RestoreQuarantined => "restore_quarantined",
        }
    }

    pub(crate) fn from_persisted(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "claimed" => Some(Self::Claimed),
            "parked_wait" => Some(Self::ParkedWait),
            "cleanup_required" => Some(Self::CleanupRequired),
            "cleanup_in_progress" => Some(Self::CleanupInProgress),
            "cleanup_backoff" => Some(Self::CleanupBackoff),
            "cleanup_exhausted" => Some(Self::CleanupExhausted),
            "deleted" => Some(Self::Deleted),
            "restore_quarantined" => Some(Self::RestoreQuarantined),
            _ => None,
        }
    }
}
