use time::OffsetDateTime;

use super::super::service::OrmAiApprovalService;
use super::super::types::AiRequestedApproval;
use crate::{AiApprovalBinding, AiApprovalId, AiCanonicalActionPreview, AiError, AiRunLease};

impl OrmAiApprovalService {
    /// Persists a pending approval and atomically parks the exact current run
    /// and tool call in `WaitingApproval`.
    ///
    /// The preview and binding must be rebuilt by server-owned code. Model
    /// prose is never an approval preview.
    ///
    /// # Errors
    ///
    /// Fails closed for a stale principal/fence, mismatched binding/tool call,
    /// invalid expiry, denied access, unavailable protection, or persistence
    /// ambiguity.
    pub async fn request_approval(
        &self,
        lease: &AiRunLease,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_with_id(
            lease,
            AiApprovalId::new(),
            binding,
            preview,
            expires_at,
            recent_mfa_required,
        )
        .await
    }

    pub(crate) async fn request_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_inner(
            lease,
            approval_id,
            binding,
            preview,
            expires_at,
            recent_mfa_required,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_parked_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: &crate::AiProviderSessionParkedWait,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_inner(
            lease,
            approval_id,
            binding,
            preview,
            expires_at,
            recent_mfa_required,
            Some(parked),
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_prepared_native_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: &crate::AiProviderSessionParkedWait,
        candidate_id: crate::AiToolCallId,
    ) -> Result<AiRequestedApproval, AiError> {
        crate::orm_support::heap_future(|| {
            self.request_approval_inner(
                lease,
                approval_id,
                binding,
                preview,
                expires_at,
                recent_mfa_required,
                Some(parked),
                Some(candidate_id),
            )
        })
        .await
    }
}
