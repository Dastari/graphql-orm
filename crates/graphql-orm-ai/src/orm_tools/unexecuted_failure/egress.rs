//! Safe failure envelope construction, egress authorization, and audit classification.

use uuid::Uuid;

use crate::{
    AiApplicationToolFailureEnvelope, AiDataSourceRef, AiEgressCapability, AiEgressManifest,
    AiError, AiProviderCallResult, AiRunLease, AiSourceTrust, DataClassification, ModelInputBlock,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::types::{AiApplicationToolCallState, AiToolResultEgressRoute};
use super::prepare::PreparedUnexecutedFailure;

pub(super) struct EvaluatedUnexecutedFailureEgress {
    pub(super) output: serde_json::Value,
    pub(super) manifest: AiEgressManifest,
    pub(super) state: AiApplicationToolCallState,
    pub(super) model_input: Option<ModelInputBlock>,
    pub(super) decision_id: Option<Uuid>,
    pub(super) manifest_hash: Option<String>,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn evaluate_unexecuted_failure_egress(
        &self,
        active_lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        prepared: &PreparedUnexecutedFailure<'_>,
        route: AiToolResultEgressRoute,
    ) -> Result<EvaluatedUnexecutedFailureEgress, AiError> {
        let provider_call = prepared.provider_call;
        let output = AiApplicationToolFailureEnvelope::new(prepared.code).to_json();
        let output_bytes = serde_json::to_vec(&output).map_err(|_| AiError::PersistenceFailed)?;
        let outbound_bytes = output_bytes
            .len()
            .checked_add(provider_call.call_id().len())
            .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
            .ok_or_else(|| AiError::InvalidInput("tool failure is too large".to_owned()))?;
        let manifest = AiEgressManifest {
            provider_profile_id: route.provider_profile_id,
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            model: provider_result.provider_model().to_owned(),
            destination: route.destination,
            destination_trust: route.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope: prepared.context.scope.clone(),
            session_id: Some(active_lease.session_id()),
            run_id: Some(active_lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: prepared.id.0.to_string(),
                classification: DataClassification::Public,
                trust: AiSourceTrust::TrustedRuntime,
            }],
            estimated_bytes: u64::try_from(outbound_bytes)
                .map_err(|_| AiError::InvalidInput("tool failure is too large".to_owned()))?,
            estimated_tokens: u64::try_from(output_bytes.len()).unwrap_or(u64::MAX),
            attachment_count: 0,
            purpose: route.purpose,
            retention: route.retention,
            residency: route.residency,
            policy_version: route.policy_version,
            consent_reference: route.consent_reference,
        };
        let decision = self
            .runtime
            .authorize_egress(active_lease.principal_reference(), &manifest)
            .await?;
        let audit_result = self.egress_audit.record(&manifest, &decision).await;
        let (state, model_input, decision_id, manifest_hash) = if audit_result.is_err() {
            // Retain the renewed fence and a terminal row even when the
            // safe rejection cannot be audited for provider disclosure.
            // Returning here would strand the row in `executing` and
            // leave the caller holding the pre-start lease.
            (
                AiApplicationToolCallState::EgressAuditFailed,
                None,
                None,
                None,
            )
        } else if decision.authorize(&manifest).is_ok() {
            (
                AiApplicationToolCallState::ExecutionFailed,
                Some(ModelInputBlock::ToolResult {
                    call_id: provider_call.call_id().to_owned(),
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    output: output.clone(),
                }),
                Some(decision.id.0),
                Some(decision.manifest_hash.clone()),
            )
        } else {
            (
                AiApplicationToolCallState::EgressDenied,
                None,
                Some(decision.id.0),
                Some(decision.manifest_hash.clone()),
            )
        };
        Ok(EvaluatedUnexecutedFailureEgress {
            output,
            manifest,
            state,
            model_input,
            decision_id,
            manifest_hash,
        })
    }
}
