//! Rehydrated broker result egress authorization, audit recording, and model input resolution.

use uuid::Uuid;

use crate::{
    AiDataSourceRef, AiEgressCapability, AiEgressManifest, AiError, AiProviderCallResult,
    AiProviderToolCall, AiRunLease, AiSourceTrust, AiToolCallId, DataClassification,
    ModelInputBlock,
};

use super::super::super::application::OrmAiApplicationToolCallService;
use super::super::super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallState, AiToolResultEgressRoute,
};

pub(super) struct BrokerEgressRequest<'a> {
    pub(super) id: AiToolCallId,
    pub(super) provider_result: &'a AiProviderCallResult,
    pub(super) provider_call: &'a AiProviderToolCall,
    pub(super) context: &'a AiApplicationToolCallContext,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) state: AiApplicationToolCallState,
    pub(super) model_output: &'a serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) source_trust: AiSourceTrust,
    pub(super) authorization_code: String,
    pub(super) outbound_bytes: usize,
}

pub(super) struct BrokerResultEgress {
    pub(super) manifest: AiEgressManifest,
    pub(super) final_state: AiApplicationToolCallState,
    pub(super) model_input: Option<ModelInputBlock>,
    pub(super) decision_id: Option<Uuid>,
    pub(super) manifest_hash: Option<String>,
    pub(super) final_authorization_code: String,
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn authorize_capability_broker_egress(
        &self,
        lease: &AiRunLease,
        request: BrokerEgressRequest<'_>,
    ) -> Result<BrokerResultEgress, AiError> {
        let BrokerEgressRequest {
            id,
            provider_result,
            provider_call,
            context,
            route,
            state,
            model_output,
            classification,
            source_trust,
            authorization_code,
            outbound_bytes,
        } = request;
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
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: id.0.to_string(),
                classification,
                trust: source_trust,
            }],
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
        let decision = self
            .runtime
            .authorize_egress(lease.principal_reference(), &manifest)
            .await?;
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

        Ok(BrokerResultEgress {
            manifest,
            final_state,
            model_input,
            decision_id,
            manifest_hash,
            final_authorization_code,
        })
    }
}
