//! Heartbeat-fenced resolver dispatch and outcome classification for unapproved tool calls.

use crate::{
    AiContentProtectionPolicy, AiError, AiProviderCallResult, AiProviderToolCall, AiRunLease,
    AiSourceTrust, AiToolCallId, AiToolDescriptor, AiToolExecutionProvenance, DataClassification,
};

use super::super::application::OrmAiApplicationToolCallService;
#[cfg(test)]
use super::super::types::AutomaticMutationTestFault;
use super::super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallState, AiConsequentialToolCallOutcome,
    ToolExecutionOutcome, UnapprovedToolMode,
};
use super::prepare::PreparedUnapprovedCall;

pub(super) struct DispatchedUnapprovedCall {
    pub(super) id: AiToolCallId,
    pub(super) context: AiApplicationToolCallContext,
    pub(super) owner_principal_kind: String,
    pub(super) owner_subject: String,
    pub(super) policy: AiContentProtectionPolicy,
    pub(super) provider_call_key: String,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_fingerprint: String,
    pub(super) provenance: Option<AiToolExecutionProvenance>,
    pub(super) outcome: ToolExecutionOutcome,
}

pub(super) enum DispatchUnapprovedCall {
    Executed {
        lease: Box<AiRunLease>,
        dispatched: Box<DispatchedUnapprovedCall>,
    },
    Recovered(AiConsequentialToolCallOutcome),
}

impl OrmAiApplicationToolCallService {
    pub(super) async fn dispatch_unapproved_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        provider_call: &AiProviderToolCall,
        prepared: PreparedUnapprovedCall,
        mode: UnapprovedToolMode,
    ) -> Result<DispatchUnapprovedCall, AiError> {
        let PreparedUnapprovedCall {
            context,
            owner_principal_kind,
            owner_subject,
            policy,
            id,
            provider_call_key,
            argument_hash: _,
            idempotency_key: _,
            descriptor,
            disclosure_fingerprint,
            request,
            generated_query,
            prepared_mutation,
            provenance,
        } = prepared;

        let provenance = provenance
            .map(|origin| origin.with_effect_execution(lease))
            .transpose()?;
        let (execution, renewed_lease) = Box::pin(self.run_service.run_with_lease_heartbeat(
            lease,
            tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                if generated_query {
                    self.runtime
                        .execute_query_capability(
                            lease.principal_reference(),
                            provider_call.tool_id(),
                            provider_call.tool_fingerprint(),
                            provider_call.arguments().clone(),
                            request.invocation.clone(),
                        )
                        .await
                } else if let Some(prepared) = prepared_mutation {
                    self.runtime
                        .execute_prepared_automatic_mutation(lease.principal_reference(), prepared)
                        .await
                } else {
                    self.runtime
                        .execute_tool_with_provenance(
                            lease.principal_reference(),
                            &descriptor.id,
                            request,
                            provenance.clone(),
                        )
                        .await
                }
            }),
        ))
        .await;
        let execution = execution.unwrap_or(Err(AiError::ToolExecutionFailed));
        let outcome = match execution {
            Ok(result) => ToolExecutionOutcome {
                state: AiApplicationToolCallState::Completed,
                model_output: result.model_output(),
                classification: result.disclosure().maximum_classification,
                source_trust: AiSourceTrust::ResolverResult,
                authorization_code: "allowed".to_owned(),
                policy_version: Some(result.policy_version().to_owned()),
                authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
                application_audit_ref: result.response().application_audit_ref.clone(),
                failure_code: None,
            },
            Err(ref error)
                if matches!(mode, UnapprovedToolMode::AutomaticMutation)
                    && !matches!(error, AiError::ToolRejectedBeforeExecution(_)) =>
            {
                return self
                    .mark_automatic_recovery(
                        &renewed_lease,
                        id,
                        provider_result.provider_response_id().map(str::to_owned),
                    )
                    .await
                    .map(DispatchUnapprovedCall::Recovered);
            }
            Err(error) => {
                let code = crate::classify_safe_application_tool_error(&error)
                    .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
                ToolExecutionOutcome {
                    state: AiApplicationToolCallState::ExecutionFailed,
                    model_output: crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                    classification: DataClassification::Public,
                    source_trust: AiSourceTrust::TrustedRuntime,
                    authorization_code: code.as_str().to_owned(),
                    policy_version: None,
                    authorization_state_digest: None,
                    application_audit_ref: None,
                    failure_code: Some(code),
                }
            }
        };
        let provenance = provenance.map(|origin| {
            match (
                outcome.policy_version.as_deref(),
                outcome.authorization_state_digest.as_deref(),
            ) {
                (Some(policy), Some(digest)) => origin.with_completed_authorization(policy, digest),
                _ => origin,
            }
        });
        #[cfg(test)]
        if let Err(error) =
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::AfterResolver)
        {
            return match self
                .mark_automatic_recovery(
                    &renewed_lease,
                    id,
                    provider_result.provider_response_id().map(str::to_owned),
                )
                .await
            {
                Ok(outcome) => Ok(DispatchUnapprovedCall::Recovered(outcome)),
                Err(_) => Err(error),
            };
        }

        Ok(DispatchUnapprovedCall::Executed {
            lease: Box::new(renewed_lease),
            dispatched: Box::new(DispatchedUnapprovedCall {
                id,
                context,
                owner_principal_kind,
                owner_subject,
                policy,
                provider_call_key,
                descriptor,
                disclosure_fingerprint,
                provenance,
                outcome,
            }),
        })
    }
}
