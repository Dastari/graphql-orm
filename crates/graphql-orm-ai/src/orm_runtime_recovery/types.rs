use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionError;
use uuid::Uuid;

use super::fence::is_epoch_not_live;
use crate::{AiCollectedRestorePlan, AiError, AiRuntimeReadinessProof};

pub(super) const BOUND_REACHED: &str =
    "runtime recovery bound reached; nothing was changed; raise it with with_limits";
pub(super) const MAXIMUM_OPERATOR_SUBJECT_BYTES: usize = 256;
pub(super) const MAXIMUM_ACKNOWLEDGEMENT_REASON_BYTES: usize = 1_024;
pub(super) const MAXIMUM_TRANSACTION_ATTEMPTS: usize = 8;

/// Redacted counts of the closure repairs one epoch transition applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct AiRuntimeClosureCounts {
    pub(super) approvals_expired: u64,
    pub(super) egress_consents_revoked: u64,
    pub(super) runs_recovery_required: u64,
    pub(super) background_submissions_closed: u64,
}

impl AiRuntimeClosureCounts {
    /// Pending, approved, or resume-claimed approvals moved to `expired`.
    pub const fn approvals_expired(self) -> u64 {
        self.approvals_expired
    }

    /// Unrevoked egress consents revoked by a restore.
    pub const fn egress_consents_revoked(self) -> u64 {
        self.egress_consents_revoked
    }

    /// Non-terminal runs moved to `RecoveryRequired` with a new generation.
    pub const fn runs_recovery_required(self) -> u64 {
        self.runs_recovery_required
    }

    /// Open provider background submissions moved to `recovery_required`.
    pub const fn background_submissions_closed(self) -> u64 {
        self.background_submissions_closed
    }

    pub(super) const fn is_empty(self) -> bool {
        self.approvals_expired == 0
            && self.egress_consents_revoked == 0
            && self.runs_recovery_required == 0
            && self.background_submissions_closed == 0
    }
}

/// Outcome of one readiness transaction.
pub(super) enum Readiness {
    Proof(AiRuntimeReadinessProof),
    Refused(AiError),
    /// The live epoch does not carry a generation the host anchor holds.
    AnchorMismatch,
}

/// Result of applying runtime closure to a restored store.
///
/// The recorded restore-closure epoch is never live. Review the plan and the
/// closed runs, then call
/// [`OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore`](super::OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore)
/// with [`Self::epoch_id`] to record a live epoch.
#[derive(Debug)]
pub struct AiAppliedRestore {
    pub(super) epoch_id: Uuid,
    pub(super) plan: AiCollectedRestorePlan,
    pub(super) closure: AiRuntimeClosureCounts,
    pub(super) repeated: bool,
}

impl AiAppliedRestore {
    /// Restore-closure epoch to acknowledge.
    pub const fn epoch_id(&self) -> Uuid {
        self.epoch_id
    }

    /// Collected plan for operator review. Its fatal issues include audits
    /// this release does not implement.
    pub fn plan(&self) -> &AiCollectedRestorePlan {
        &self.plan
    }

    /// Closure repairs applied by this call.
    pub const fn closure(&self) -> AiRuntimeClosureCounts {
        self.closure
    }

    /// Whether this call found the store already closed by an earlier
    /// reconcile on this deployment, changed nothing, and returned that
    /// epoch instead of recording another.
    pub const fn is_repeat(&self) -> bool {
        self.repeated
    }
}

pub(super) fn valid_text(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

pub(super) fn bounded_limit(maximum: usize) -> i64 {
    i64::try_from(maximum.saturating_add(1)).unwrap_or(i64::MAX)
}

pub(super) fn bound_reached() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::Conflict, BOUND_REACHED)
}

pub(super) fn retryable(error: &TransactionError) -> bool {
    let public = error.public_error();
    public.message != BOUND_REACHED
        && (matches!(error, TransactionError::Retryable(_))
            || matches!(
                public.code,
                OrmErrorCode::Conflict | OrmErrorCode::ConstraintViolation
            ))
}

pub(super) fn map_transaction(error: TransactionError) -> AiError {
    let public = error.public_error();
    if !is_epoch_not_live(public) && public.message == BOUND_REACHED {
        return AiError::InvalidConfiguration(BOUND_REACHED.to_owned());
    }
    crate::orm_support::map_transaction(error)
}
