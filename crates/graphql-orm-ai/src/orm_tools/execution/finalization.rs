//! Post-resolver result bounding, disclosure retention, egress authorization, protection, and persistence.

use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::PreparedToolCallFinish;
use crate::{
    AiDataSourceRef, AiEgressCapability, AiEgressManifest, AiError, AiProviderCallResult,
    AiProviderToolCall, AiRunLease, DataClassification, ModelInputBlock,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{
    classification_value, protection_context, safe_failure_disclosure_fingerprint,
};
#[cfg(test)]
use super::super::types::AutomaticMutationTestFault;
use super::super::types::{
    AiApplicationToolCallState, AiConsequentialToolCallOutcome, AiPersistedApplicationToolCall,
    AiToolResultEgressRoute, ToolExecutionOutcome, UnapprovedToolMode,
};
use super::dispatch::DispatchedUnapprovedCall;

impl OrmAiApplicationToolCallService {
    pub(super) async fn finalize_unapproved_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        provider_call: &AiProviderToolCall,
        dispatched: Box<DispatchedUnapprovedCall>,
        route: AiToolResultEgressRoute,
        #[cfg_attr(not(test), allow(unused_variables))] mode: UnapprovedToolMode,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        let DispatchedUnapprovedCall {
            id,
            context,
            owner_principal_kind,
            owner_subject,
            policy,
            provider_call_key,
            descriptor,
            disclosure_fingerprint,
            provenance,
            outcome:
                ToolExecutionOutcome {
                    state,
                    model_output,
                    classification,
                    source_trust,
                    authorization_code,
                    policy_version,
                    authorization_state_digest,
                    application_audit_ref,
                    failure_code,
                },
        } = *dispatched;

        #[cfg(test)]
        self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::SerializeResult)?;
        let output_bytes =
            serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        #[cfg(test)]
        self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::BoundResult)?;
        if output_bytes.len() > self.limits.maximum_model_output_bytes {
            return Err(AiError::ToolExecutionFailed);
        }
        let retained = match (&provenance, failure_code) {
            (Some(origin), None)
                if descriptor.result_media.is_some()
                    || classification >= DataClassification::Restricted =>
            {
                Some(
                    Box::pin(self.retain_disclosure_source(
                        lease,
                        &descriptor,
                        origin,
                        &context,
                        &policy,
                        &model_output,
                        &disclosure_fingerprint,
                        classification,
                        source_trust,
                    ))
                    .await?,
                )
            }
            _ => None,
        };
        let retained_context = if retained.is_some() {
            Some(
                self.reopen_tool_result_source(
                    lease,
                    id,
                    crate::AiToolResultDisclosurePurpose::ToolResult,
                )
                .await?,
            )
        } else {
            None
        };
        let outbound_bytes = output_bytes
            .len()
            .checked_add(provider_call.call_id().len())
            .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
            .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?;

        #[cfg(test)]
        self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::ReauthorizeResult)?;
        self.current_access(lease, &context.scope).await?;
        let manifest = AiEgressManifest {
            provider_profile_id: route.provider_profile_id,
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            model: provider_result.provider_model().to_owned(),
            destination: route.destination,
            destination_trust: route.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope: context.scope.clone(),
            session_id: Some(lease.session_id()),
            run_id: Some(lease.run_id()),
            sources: vec![
                retained_context
                    .as_ref()
                    .map(|source| source.data_source())
                    .unwrap_or_else(|| AiDataSourceRef {
                        kind: "application_tool_result".to_owned(),
                        reference: id.0.to_string(),
                        classification,
                        trust: source_trust,
                    }),
            ],
            estimated_bytes: u64::try_from(outbound_bytes)
                .map_err(|_| AiError::InvalidInput("tool result is too large".to_owned()))?,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: route.purpose,
            retention: route.retention,
            residency: route.residency,
            policy_version: route.policy_version,
            consent_reference: route.consent_reference,
        };
        let decision = if let Some(source) = &retained_context {
            self.runtime
                .authorize_tool_source_egress(
                    lease.principal_reference(),
                    &manifest,
                    std::slice::from_ref(source),
                )
                .await?
        } else {
            self.runtime
                .authorize_egress(lease.principal_reference(), &manifest)
                .await?
        };
        let audit_result = self.egress_audit.record(&manifest, &decision).await;
        let (final_state, model_input, decision_id, manifest_hash, final_authorization_code) =
            if audit_result.is_err() {
                (
                    AiApplicationToolCallState::EgressAuditFailed,
                    None,
                    None,
                    None,
                    "egress_audit_failed".to_owned(),
                )
            } else if decision.authorize(&manifest).is_err() {
                (
                    AiApplicationToolCallState::EgressDenied,
                    None,
                    Some(decision.id.0),
                    Some(decision.manifest_hash.clone()),
                    "egress_denied".to_owned(),
                )
            } else {
                (
                    state,
                    Some(ModelInputBlock::ToolResult {
                        call_id: provider_call.call_id().to_owned(),
                        tool_id: provider_call.tool_id().as_str().to_owned(),
                        output: model_output.clone(),
                    }),
                    Some(decision.id.0),
                    Some(decision.manifest_hash.clone()),
                    authorization_code,
                )
            };
        #[cfg(test)]
        self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::ProtectResult)?;
        let protected_result = if let Some(retained) = &retained {
            retained.protected_result.clone()
        } else {
            self.protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                model_output,
            )
            .await?
        };
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let protected_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &context.scope,
                ),
                json!({
                    "toolCallId": id.0,
                    "runId": lease.run_id().0,
                    "toolId": provider_call.tool_id().as_str(),
                    "state": final_state.as_str(),
                }),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                json!({
                    "toolCallId": id.0,
                    "runId": lease.run_id().0,
                    "toolId": provider_call.tool_id().as_str(),
                    "state": final_state.as_str(),
                }),
            )
            .await?;
        #[cfg(test)]
        self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::FinishResult)?;
        let renewed = self
            .run_service
            .finish_tool_call_with_source(
                lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: final_state.as_str().to_owned(),
                    protected_result,
                    authorization_code: final_authorization_code,
                    authorization_policy_version: policy_version,
                    authorization_state_digest,
                    disclosure_schema_fingerprint: if failure_code.is_some() {
                        safe_failure_disclosure_fingerprint()
                    } else {
                        disclosure_fingerprint
                    },
                    result_classification: classification_value(classification).to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref,
                    event_id,
                    inbox_event_id,
                    protected_event,
                    protected_inbox_event,
                    correlation_id: context.correlation_id,
                    expected_provider_call_key: provider_call_key,
                    expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    expected_owner_principal_kind: owner_principal_kind,
                    expected_owner_subject: owner_subject,
                    expected_scope_kind: context.scope.kind,
                    expected_scope_id: context.scope.id,
                    expected_tenant_id: context.scope.tenant_id,
                },
                retained.map(|source| source.protected_source),
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::Persisted(Box::new(
            AiPersistedApplicationToolCall {
                id,
                provider_call_id: provider_call.call_id().to_owned(),
                state: final_state,
                model_input,
                egress_manifest: decision_id.map(|_| manifest),
                failure_code,
                lease: renewed,
            },
        )))
    }
}
