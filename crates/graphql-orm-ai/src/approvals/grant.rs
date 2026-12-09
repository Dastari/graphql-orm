use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::AiApprovalBinding;
use crate::{AiApprovalId, AiError};

/// Persisted lifecycle state for a one-shot approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiApprovalState {
    /// Awaiting an authorized human decision.
    Pending,
    /// Approved for one exact future consumption.
    Approved,
    /// Claimed by one fenced worker for immediate fresh validation and
    /// one-shot consumption; the action has not executed.
    ResumeClaimed,
    /// Explicitly denied.
    Denied,
    /// Binding or time window is no longer current.
    Expired,
    /// Previously approved authority was revoked.
    Revoked,
    /// The exact approved action was consumed once.
    Consumed,
}

/// Exact approved decision before transactional one-shot consumption.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiApprovalGrant {
    /// Approval identifier.
    pub id: AiApprovalId,
    /// Complete action-envelope hash.
    pub binding_hash: String,
    /// Human approver subject.
    pub approver_subject: String,
    /// Current approval state.
    pub state: AiApprovalState,
    /// Decision timestamp.
    pub approved_at: OffsetDateTime,
    /// Exclusive expiry timestamp.
    pub expires_at: OffsetDateTime,
}

impl AiApprovalGrant {
    /// Validates this grant against a freshly rebuilt action envelope.
    ///
    /// This check does not consume the approval and does not replace fresh
    /// resolver authorization. Persistence must atomically transition the
    /// matching approved row to `Consumed` before executing a side effect.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] for a stale, expired, mismatched,
    /// or non-consumable grant state.
    pub fn authorize(
        &self,
        current_binding: &AiApprovalBinding,
        now: OffsetDateTime,
    ) -> Result<AuthorizedAiApproval, AiError> {
        if !matches!(
            self.state,
            AiApprovalState::Approved | AiApprovalState::ResumeClaimed
        ) || now < self.approved_at
            || now >= self.expires_at
            || self.binding_hash != current_binding.stable_hash()
        {
            return Err(AiError::Forbidden);
        }
        Ok(AuthorizedAiApproval {
            approval_id: self.id,
            binding_hash: self.binding_hash.clone(),
        })
    }
}

/// Opaque proof that an unexpired grant matched a freshly rebuilt action envelope.
#[derive(Clone, Debug)]
pub struct AuthorizedAiApproval {
    pub(super) approval_id: AiApprovalId,
    pub(super) binding_hash: String,
}

impl AuthorizedAiApproval {
    /// Returns the approval identifier for atomic consumption and audit linkage.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Returns the exact action-envelope hash.
    pub fn binding_hash(&self) -> &str {
        &self.binding_hash
    }
}

/// Opaque proof that the exact grant was atomically consumed once.
///
/// This proves only one-shot approval consumption. It does not prove current
/// resolver authorization, unchanged resource versions, or successful domain
/// mutation execution. Clones share one in-process execution claim: an approved
/// runtime dispatch can be attempted at most once across all clones. A failed
/// dispatch still spends that claim. This is not a durable domain-idempotence
/// token or proof that the application mutation committed.
#[derive(Clone, Debug)]
pub struct ConsumedAiApproval {
    approval_id: AiApprovalId,
    binding_hash: String,
    consumed_at: OffsetDateTime,
    execution_claimed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl ConsumedAiApproval {
    pub(crate) fn new(authorized: AuthorizedAiApproval, consumed_at: OffsetDateTime) -> Self {
        Self {
            approval_id: authorized.approval_id,
            binding_hash: authorized.binding_hash,
            consumed_at,
            execution_claimed: Default::default(),
        }
    }

    pub(crate) fn claim_execution(&self) -> Result<(), crate::AiError> {
        self.execution_claimed
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| crate::AiError::Forbidden)
    }

    /// Consumed approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Exact action-envelope hash that was consumed.
    pub fn binding_hash(&self) -> &str {
        &self.binding_hash
    }

    /// Atomic consumption timestamp.
    pub const fn consumed_at(&self) -> OffsetDateTime {
        self.consumed_at
    }
}
