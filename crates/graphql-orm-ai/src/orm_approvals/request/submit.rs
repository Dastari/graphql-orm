use time::OffsetDateTime;

use super::super::service::OrmAiApprovalService;
use super::super::support::{canonical_second, validate_binding_fields};
use super::super::types::AiRequestedApproval;
use crate::{
    AiApprovalAccessEvidence, AiApprovalAction, AiApprovalBinding, AiApprovalId,
    AiCanonicalActionPreview, AiError, AiRunLease,
};

impl OrmAiApprovalService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn request_approval_inner(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        native_candidate: Option<crate::AiToolCallId>,
    ) -> Result<AiRequestedApproval, AiError> {
        if approval_id.0.is_nil() {
            return Err(AiError::InvalidInput(
                "approval identity is invalid".to_owned(),
            ));
        }
        binding.validate(&preview)?;
        if binding.session_id != lease.session_id()
            || binding.principal_reference_fingerprint
                != AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        validate_binding_fields(&binding)?;
        let now = canonical_second(self.clock.now());
        let expires_at = canonical_second(expires_at);
        if expires_at <= now || expires_at - now > self.limits.maximum_approval_lifetime {
            return Err(AiError::InvalidInput(
                "approval expiry is invalid".to_owned(),
            ));
        }
        let resolved =
            crate::orm_support::heap_future(|| self.resolve_current(lease.principal_reference()))
                .await?;
        if native_candidate.is_some_and(|id| id != binding.tool_call_id)
            || (native_candidate.is_some() && parked.is_none())
        {
            return Err(AiError::Conflict);
        }
        let high_impact = crate::orm_support::heap_future(|| {
            self.require_registered_binding(
                lease,
                &binding,
                if native_candidate.is_some() {
                    "approval_prepared"
                } else {
                    "executing"
                },
            )
        })
        .await?;
        // A caller may add step-up to any approval but can never waive it for
        // a HighImpact tool call.
        let recent_mfa_required = recent_mfa_required || high_impact;
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Request,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let evidence = AiApprovalAccessEvidence::from_binding(approval_id, &binding, &preview);
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_bound_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Request,
                &evidence,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let prepared = self
            .prepare_approval_request(
                lease,
                approval_id,
                binding,
                &preview,
                expires_at,
                recent_mfa_required,
                resolved.principal(),
                parked,
                native_candidate.is_some(),
            )
            .await?;
        let lease = if let Some(candidate_id) = native_candidate {
            crate::orm_support::heap_future(|| {
                self.run_service
                    .request_prepared_native_approval(lease, prepared, candidate_id)
            })
            .await?
        } else {
            crate::orm_support::heap_future(|| self.run_service.request_approval(lease, prepared))
                .await?
        };
        Ok(AiRequestedApproval { approval_id, lease })
    }
}
