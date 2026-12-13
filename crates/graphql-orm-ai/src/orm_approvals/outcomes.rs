use crate::{AiApprovalId, AiRunLease, ConsumedAiApproval};

/// Result of parking a fenced run on one exact approval.
#[derive(Clone, Debug)]
pub struct AiRequestedApproval {
    pub(super) approval_id: AiApprovalId,
    pub(super) lease: AiRunLease,
}

impl AiRequestedApproval {
    /// Pending approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Waiting-approval fence proof.
    ///
    /// Stateless waits retain their renewed active lease. Retained-provider
    /// waits have atomically released the ordinary lease; this value carries
    /// only the exact source attempt and latest parked checkpoint for the
    /// confirmation handoff and cannot authorize another run mutation.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result and returns its waiting fence proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}

/// Result proving one-shot approval consumption and the renewed running fence.
#[derive(Clone, Debug)]
pub struct AiConsumedApproval {
    pub(super) approval: ConsumedAiApproval,
    pub(super) lease: AiRunLease,
}

impl AiConsumedApproval {
    /// Opaque exact consumption proof.
    pub fn approval(&self) -> &ConsumedAiApproval {
        &self.approval
    }

    /// Renewed running lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result into its proof and lease.
    pub fn into_parts(self) -> (ConsumedAiApproval, AiRunLease) {
        (self.approval, self.lease)
    }
}
