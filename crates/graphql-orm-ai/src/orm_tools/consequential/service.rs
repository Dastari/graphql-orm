//! `OrmAiConsequentialToolCallService` type, constructors, and public approval-request entry point.

use std::sync::Arc;

use agql_auth::Clock;

use crate::{
    AiEgressDecisionAudit, AiError, AiProviderCallResult, AiRunLease, AiRuntime, AiToolCallId,
    OrmAiApprovalService, OrmAiRunService,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallLimits, AiCanonicalActionPreviewBuilder,
    AiRequestedConsequentialToolCall,
};

/// ORM-backed supervised mutation lifecycle around exact one-shot approvals.
///
/// The service deliberately separates model-visible discovery, preview and
/// approval staging, atomic consumption, fresh resolver authorization, and
/// result egress. It never executes model-authored GraphQL or treats approval
/// as a replacement for current application authorization.
pub struct OrmAiConsequentialToolCallService {
    pub(in crate::orm_tools) application_tools: OrmAiApplicationToolCallService,
    pub(in crate::orm_tools) approval_service: OrmAiApprovalService,
    pub(in crate::orm_tools) preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
    pub(in crate::orm_tools) provider_session_service:
        Option<Arc<dyn crate::AiProviderSessionService>>,
}

impl OrmAiConsequentialToolCallService {
    pub(crate) fn application_tools(&self) -> &OrmAiApplicationToolCallService {
        &self.application_tools
    }

    /// Creates a supervised consequential tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        approval_service: OrmAiApprovalService,
        preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            application_tools: OrmAiApplicationToolCallService::new(
                run_service,
                runtime,
                egress_audit,
                clock,
                limits,
            ),
            approval_service,
            preview_builder,
            provider_session_service: None,
        }
    }

    /// Enables exact retained-session parking across approval waits.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    /// Stages one exact provider-requested supervised application mutation and
    /// parks the run for human approval.
    ///
    /// The service rehydrates current access, validates exact provider/catalog
    /// binding, preauthorizes current host tool policy, asks trusted host code
    /// for a canonical version-bound preview, protects the arguments, creates
    /// the fenced tool row, and binds an expiring one-shot approval. No domain
    /// mutation executes in this method.
    ///
    /// # Errors
    ///
    /// Fails closed for stale provider/fence/session binding, a disabled or
    /// non-supervised descriptor, malformed/oversized arguments, current
    /// access or tool-policy denial, incomplete preview, unavailable content
    /// protection, invalid expiry, or persistence ambiguity. For a retained
    /// continuation the approval, protected `approval_wait_parked` checkpoint,
    /// nonterminal source-attempt outcome and ordinary lease release commit in
    /// one transaction. If staging fails before that transaction, no
    /// application side effect has occurred and the exact provider binding is
    /// sent through the existing cleanup boundary.
    pub async fn request_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let id = AiToolCallId::new();
        let prepared = self
            .prepare_consequential_request(lease, provider_result, context, id)
            .await?;
        let active_lease = self
            .application_tools
            .run_service
            .begin_tool_call(lease, prepared.call)
            .await?;
        self.request_prepared_approval_inner(
            &active_lease,
            provider_result,
            id,
            prepared.binding,
            prepared.preview,
            expires_at,
            recent_mfa_required,
            false,
        )
        .await
    }
}
