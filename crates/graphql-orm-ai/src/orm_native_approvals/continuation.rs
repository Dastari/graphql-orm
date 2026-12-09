//! Building egress-authorized continuations for approved native tool outcomes.

use super::native_receipt_hash;
use crate::{AiRunLease, ModelInputBlock};

impl crate::OrmAiConsequentialToolCallService {
    pub(crate) async fn native_approved_outcome_continuation(
        &self,
        lease: &AiRunLease,
        result: &crate::AiPersistedApplicationToolCall,
        continuation: crate::ModelContinuation,
        reasoning: crate::ModelReasoningEffort,
        route: &crate::AiToolResultEgressRoute,
    ) -> Result<(crate::AiAgentContinuation, uuid::Uuid), crate::AiError> {
        use crate::{AiDataSourceRef, AiError, AiSourceTrust, DataClassification};
        if result.lease().run_id() != lease.run_id()
            || result.lease().attempt_id() != lease.attempt_id()
            || result.lease().lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        let original = result.egress_manifest().ok_or(AiError::EgressDenied)?;
        if !route.matches_manifest(
            original,
            lease,
            &original.scope,
            &original.provider_kind,
            &original.model,
        ) {
            return Err(AiError::Conflict);
        }
        self.application_tools()
            .current_access(lease, &original.scope)
            .await?;
        let Some(ModelInputBlock::ToolResult {
            call_id,
            tool_id,
            output,
        }) = result.model_input()
        else {
            return Err(AiError::Conflict);
        };
        let value = serde_json::json!({
            "formatVersion":1, "kind":"FrameworkApprovedToolOutcome",
            "toolCallId":result.id().0,"providerCallId":call_id,"toolId":tool_id,
            "state":match result.state() { crate::AiApplicationToolCallState::Completed => "completed", crate::AiApplicationToolCallState::ExecutionFailed => "execution_failed", _ => return Err(AiError::EgressDenied) },"output":output,
        });
        let mut manifest = original.clone();
        manifest.sources.push(AiDataSourceRef {
            kind: "native_approved_outcome".to_owned(),
            reference: native_receipt_hash(&value)?,
            classification: DataClassification::Internal,
            trust: AiSourceTrust::TrustedRuntime,
        });
        manifest.estimated_bytes = u64::try_from(
            serde_json::to_vec(&ModelInputBlock::Json {
                value: value.clone(),
            })
            .map_err(|_| AiError::PersistenceFailed)?
            .len(),
        )
        .map_err(|_| AiError::PersistenceFailed)?;
        // Use a conservative byte-sized token estimate for the entire new
        // wrapper; the prior tool result estimate did not include this framing.
        manifest.estimated_tokens = manifest.estimated_bytes;
        let tools = self.application_tools();
        let decision = if original
            .sources
            .iter()
            .any(|source| source.reference.starts_with("v2:"))
        {
            let source = tools
                .reopen_tool_result_source(
                    lease,
                    result.id(),
                    crate::AiToolResultDisclosurePurpose::Continuation,
                )
                .await?;
            if original.sources.as_slice() != [source.data_source()] {
                return Err(AiError::EgressDenied);
            }
            tools
                .runtime()
                .authorize_tool_source_egress(
                    lease.principal_reference(),
                    &manifest,
                    std::slice::from_ref(&source),
                )
                .await?
        } else {
            tools
                .runtime()
                .authorize_egress(lease.principal_reference(), &manifest)
                .await?
        };
        tools.egress_audit().record(&manifest, &decision).await?;
        decision.authorize(&manifest)?;
        Ok((
            crate::AiAgentContinuation::from_native_approved_outcome(
                continuation,
                reasoning,
                value,
                manifest,
            )?,
            decision.id.0,
        ))
    }
}
