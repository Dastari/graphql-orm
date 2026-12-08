use std::fmt;

use agql_auth::PrincipalReference;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{AiError, AiRunId, AiSessionId};

use super::{AiProviderSessionCursor, AiProviderSessionDescriptor};

/// Exact provider-session lease bound to one current run fence.
///
/// Fields are private so a host cannot manufacture resume authority. The
/// claim contains no cursor; opening it rehydrates the current principal and
/// rechecks the binding, session, scope, provider descriptor, and run fence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderSessionClaim {
    pub(crate) binding_id: Uuid,
    pub(crate) session_id: AiSessionId,
    pub(crate) run_id: AiRunId,
    pub(crate) attempt_id: Uuid,
    pub(crate) run_lease_generation: i64,
    pub(crate) binding_claim_generation: i64,
    pub(crate) binding_row_version: i64,
    pub(crate) claim_expires_at: OffsetDateTime,
    pub(crate) through_message_sequence: i64,
    pub(crate) transcript_fingerprint: String,
    pub(crate) principal_reference: PrincipalReference,
    pub(crate) descriptor: AiProviderSessionDescriptor,
}

impl AiProviderSessionClaim {
    /// Durable binding identity.
    pub const fn binding_id(&self) -> Uuid {
        self.binding_id
    }

    /// Owning AI session.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Exact run holding the binding.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Exact run attempt holding the binding.
    pub const fn attempt_id(&self) -> Uuid {
        self.attempt_id
    }

    /// Exact run fencing generation.
    pub const fn run_lease_generation(&self) -> i64 {
        self.run_lease_generation
    }

    /// Monotonic provider-session claim generation.
    pub const fn binding_claim_generation(&self) -> i64 {
        self.binding_claim_generation
    }

    /// Claim expiry.
    pub const fn claim_expires_at(&self) -> OffsetDateTime {
        self.claim_expires_at
    }

    /// Durable transcript watermark before the current run.
    pub const fn through_message_sequence(&self) -> i64 {
        self.through_message_sequence
    }

    pub(crate) fn transcript_fingerprint(&self) -> &str {
        &self.transcript_fingerprint
    }

    /// Exact provider/runtime descriptor.
    pub const fn descriptor(&self) -> &AiProviderSessionDescriptor {
        &self.descriptor
    }
}

/// Authorized cursor opened for one exact provider-session claim.
#[derive(Clone)]
pub struct AiOpenedProviderSession {
    claim: AiProviderSessionClaim,
    cursor: AiProviderSessionCursor,
    activation: AiProviderSessionActivation,
}

impl AiOpenedProviderSession {
    pub(crate) fn new(claim: AiProviderSessionClaim, cursor: AiProviderSessionCursor) -> Self {
        Self {
            claim,
            cursor,
            activation: AiProviderSessionActivation::ExistingRetained,
        }
    }

    pub(crate) fn activate_newly_bound_empty(
        mut self,
        binding: crate::AiProviderRunBinding,
        created_cursor: &AiProviderSessionCursor,
    ) -> Result<Self, AiError> {
        if self.claim.session_id != binding.session_id()
            || self.claim.run_id != binding.run_id()
            || self.claim.attempt_id != binding.attempt_id()
            || self.claim.run_lease_generation != binding.lease_generation()
            || !binding.matches_principal_reference(&self.claim.principal_reference)
            || self.cursor != *created_cursor
        {
            return Err(AiError::Conflict);
        }
        self.activation = AiProviderSessionActivation::NewlyBoundEmpty;
        Ok(self)
    }

    /// Exact fenced claim receiving provider transport.
    pub const fn claim(&self) -> &AiProviderSessionClaim {
        &self.claim
    }

    /// Opaque cursor for the trusted provider adapter.
    pub const fn cursor(&self) -> &AiProviderSessionCursor {
        &self.cursor
    }

    #[cfg_attr(
        not(any(test, feature = "provider-codex-app-server")),
        allow(dead_code)
    )]
    pub(crate) const fn activation(&self) -> AiProviderSessionActivation {
        self.activation
    }
}

impl fmt::Debug for AiOpenedProviderSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiOpenedProviderSession")
            .field("claim", &self.claim)
            .field("cursor", &self.cursor)
            .field("activation", &self.activation)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AiProviderSessionActivation {
    NewlyBoundEmpty,
    ExistingRetained,
}

/// Exact durable assistant-output proof used to advance a provider session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiProviderSessionCommit {
    assistant_message_id: Uuid,
    through_message_sequence: i64,
    transcript_fingerprint: String,
}

impl AiProviderSessionCommit {
    /// Creates a commit proof supplied after ordinary protected assistant
    /// output persistence.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a nil message, non-positive
    /// watermark, or malformed transcript fingerprint.
    pub fn new(
        assistant_message_id: Uuid,
        through_message_sequence: i64,
        transcript_fingerprint: impl Into<String>,
    ) -> Result<Self, AiError> {
        let commit = Self {
            assistant_message_id,
            through_message_sequence,
            transcript_fingerprint: transcript_fingerprint.into(),
        };
        if commit.assistant_message_id.is_nil()
            || commit.through_message_sequence <= 0
            || !crate::valid_sha256(&commit.transcript_fingerprint)
        {
            return Err(AiError::InvalidInput(
                "invalid provider-session commit".to_owned(),
            ));
        }
        Ok(commit)
    }

    /// Durable assistant message that closed the provider turn.
    pub const fn assistant_message_id(&self) -> Uuid {
        self.assistant_message_id
    }

    /// Inclusive durable message prefix represented after the turn.
    pub const fn through_message_sequence(&self) -> i64 {
        self.through_message_sequence
    }

    /// Canonical durable transcript-prefix fingerprint.
    pub fn transcript_fingerprint(&self) -> &str {
        &self.transcript_fingerprint
    }
}

/// Derives the transcript fingerprint of a thread that retained one exact
/// interrupted user prompt and no reply.
///
/// The value chains the binding's previous fingerprint, so it is an opaque
/// crate-owned continuation of the same commit chain rather than anything a
/// host can recompute from message content alone. Hosts echo the stored
/// fingerprint from the binding view into the next turn plan exactly as they
/// do after an ordinary commit.
pub(crate) fn interrupted_turn_transcript_fingerprint(
    previous_transcript_fingerprint: &str,
    session_id: AiSessionId,
    run_id: AiRunId,
    input_message_id: Uuid,
    through_message_sequence: i64,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/provider-session-interrupted-turn/v1\0");
    digest.update(previous_transcript_fingerprint.as_bytes());
    digest.update(session_id.0.as_bytes());
    digest.update(run_id.0.as_bytes());
    digest.update(input_message_id.as_bytes());
    digest.update(through_message_sequence.to_be_bytes());
    hex::encode(digest.finalize())
}
