//! Protected tool-result source reopening and integrity verification.

use crate::persistence::{AiRunRecord, AiRunStepRecord, AiSessionRecord, AiToolCallRecord};
use crate::tool_media::RetainedToolResultSource;
use crate::{
    AiError, AiRunLease, AiScope, AiSourceTrust, AiToolCallId, AiToolId,
    AiToolResultDisclosureContext, AiToolResultDisclosurePurpose,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{
    canonical_json_hash, classification_value, protection_context, validate_session_binding,
};
use super::references::extract_references_at_capture;

impl OrmAiApplicationToolCallService {
    /// Reopens one original protected tool-result source under the current disclosure lease.
    /// This derives identity from retained owner records and independently checks arguments,
    /// result bytes, immutable profile and selected references. It never repeats the tool.
    /// Legacy results without retained source metadata gain no source-specific allowance.
    ///
    /// # Errors
    /// Returns a safe error for a cancelled/stale fence, inaccessible scope, missing/purged result,
    /// changed descriptor, mismatched origin/content/resource or invalid protection envelope.
    pub async fn reopen_tool_result_source(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
        purpose: AiToolResultDisclosurePurpose,
    ) -> Result<AiToolResultDisclosureContext, AiError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            Box::pin(self.reopen_tool_result_source_inner(lease, id, purpose)),
        )
        .await
        .map_err(|_| AiError::ToolExecutionFailed)?
    }

    async fn reopen_tool_result_source_inner(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
        purpose: AiToolResultDisclosurePurpose,
    ) -> Result<AiToolResultDisclosureContext, AiError> {
        self.run_service
            .validate_tool_disclosure_fence(lease)
            .await?;
        let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &id.0)
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::NotFound)?;
        let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &id.0)
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::NotFound)?;
        let original_run =
            AiRunRecord::find_by_id(self.run_service.custody_database(), &call.run_id)
                .await
                .map_err(|_| AiError::PersistenceFailed)?
                .ok_or(AiError::NotFound)?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|_| AiError::PersistenceFailed)?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let principal = self.current_access(lease, &scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &scope)
            .await?;
        if !policy.ready
            || policy.scope != scope
            || call.payload_purged_at.is_some()
            || original_run.session_id != lease.session_id().0
            || step.run_id != call.run_id
            || step.lease_generation != call.lease_generation
            || step.step_kind != "application_tool"
            || !(matches!(
                call.state.as_str(),
                "completed" | "execution_failed" | "egress_denied" | "egress_audit_failed"
            ) && step.state == call.state
                && call.completed_at.is_some()
                && step.finished_at.is_some()
                || call.state == "source_retained" && step.state == "running")
        {
            return Err(AiError::Conflict);
        }
        let source_value = self
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result_source",
                    &scope,
                ),
                call.protected_result_source
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?;
        let source: RetainedToolResultSource =
            serde_json::from_value(source_value).map_err(|_| AiError::PersistenceFailed)?;
        let descriptor = self
            .runtime
            .tool_catalog()
            .descriptor(&AiToolId::parse(call.tool_id.clone())?)
            .cloned()
            .ok_or(AiError::Forbidden)?;
        let origin = &source.execution;
        let original_principal: agql_auth::PrincipalReference =
            serde_json::from_value(original_run.principal_reference)
                .map_err(|_| AiError::PersistenceFailed)?;
        if source.scope != scope
            || source.principal != original_principal
            || origin.run_id().0 != call.run_id
            || origin.session_id() != lease.session_id()
            || origin.tool_call_id() != id
            || source.effect_lease_generation != call.lease_generation
            || origin.effect_attempt_id() != Some(source.effect_attempt_id)
            || origin.effect_lease_generation() != Some(source.effect_lease_generation)
            || source.provider_cursor_fingerprint.as_deref() != origin.provider_cursor_fingerprint()
            || origin.approval_id().map(|id| id.0) != call.approval_id
            || (call.state != "source_retained"
                && (call.result_classification.as_deref()
                    != Some(classification_value(source.classification))
                    || call.disclosure_schema_fingerprint.as_deref()
                        != Some(source.disclosure_fingerprint.as_str())))
            || origin.provider_call_id() != call.provider_call_id
            || origin.tool_fingerprint() != call.tool_fingerprint
            || descriptor.fingerprint != call.tool_fingerprint
            || origin.argument_hash() != call.argument_hash
            || origin.provider_kind().as_str()
                != call.provider_kind.as_deref().ok_or(AiError::Conflict)?
            || origin.provider_model() != call.provider_model.as_deref().ok_or(AiError::Conflict)?
            || origin.provider_response_id() != call.provider_response_id.as_deref()
            || Some(origin.budget_reservation_id().0) != call.budget_reservation_id
            || source.delegation_reference != call.delegation_reference
            || call.execution_provenance.as_ref()
                != Some(&serde_json::to_value(origin).map_err(|_| AiError::PersistenceFailed)?)
        {
            return Err(AiError::Conflict);
        }
        let arguments = self
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &scope,
                ),
                call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let output = self
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &scope,
                ),
                call.protected_result.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        if canonical_json_hash(&arguments)? != call.argument_hash
            || canonical_json_hash(&output)? != source.result_sha256
            || source.images != extract_references_at_capture(&descriptor, &output)?
            || descriptor.graphql_contract.as_ref().is_none_or(|contract| {
                contract.disclosure_schema_fingerprint != source.disclosure_fingerprint
            })
            || !matches!(
                source.trust,
                AiSourceTrust::ResolverResult | AiSourceTrust::TrustedRuntime
            )
        {
            return Err(AiError::Conflict);
        }
        self.run_service
            .validate_tool_disclosure_fence(lease)
            .await?;
        AiToolResultDisclosureContext::from_retained(source, lease, purpose)
    }
}
