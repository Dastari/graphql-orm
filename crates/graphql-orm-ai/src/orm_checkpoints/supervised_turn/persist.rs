//! Post-mutation supervised tool-batch checkpoint persistence.

use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use super::validation::SupervisedAuthorityExpectation;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{enforce_size, validate_session_binding};
use crate::orm_checkpoints::types::{
    AiAdoptedSupervisedProviderTurn, AiProtectedSupervisedToolBatch,
};
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{AiError, AiPersistedApplicationToolCall, ContentProtectionContext};

impl OrmAiCoordinatorCheckpointService {
    /// Protects the exact result of one adopted, approved supervised mutation.
    ///
    /// The resulting checkpoint remains linked to the current running fence
    /// and contains the exact provider-retained continuation, protected tool
    /// result, egress manifest, approval-bound tool identity, current rule
    /// fingerprint, and cumulative usage. This method does not authorize the
    /// next provider request and does not make cross-generation adoption
    /// replay-safe by itself.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing/checkpoint linkage, swapped or
    /// non-model-visible tool results, changed current authority/rules,
    /// invalid egress evidence, protection failure, or persistence ambiguity.
    pub async fn persist_supervised_tool_batch(
        &self,
        adopted: AiAdoptedSupervisedProviderTurn,
        completed: &AiPersistedApplicationToolCall,
    ) -> Result<AiProtectedSupervisedToolBatch, AiError> {
        if adopted.native.is_some() {
            return Err(AiError::Conflict);
        }
        let lease = completed.lease();
        if lease.state() != crate::AiRunState::Running
            || lease.latest_checkpoint_id() != Some(adopted.checkpoint_id)
            || completed.id() != adopted.tool_call_id
        {
            return Err(AiError::Conflict);
        }
        let provider_tool = adopted
            .provider_result
            .tool_calls
            .first()
            .filter(|_| adopted.provider_result.tool_calls.len() == 1)
            .ok_or(AiError::Conflict)?;
        let manifest = completed
            .egress_manifest()
            .filter(|manifest| {
                adopted.result_egress_route.matches_manifest(
                    manifest,
                    lease,
                    &adopted.scope,
                    adopted.provider_result.provider_kind.as_str(),
                    &adopted.provider_result.provider_model,
                ) && manifest.sources.len() == 1
                    && manifest.sources[0].kind == "application_tool_result"
                    && crate::tool_media::source_call_hint(&manifest.sources[0].reference)
                        == Some(completed.id().0)
            })
            .ok_or(AiError::EgressDenied)?;
        if completed.provider_call_id() != provider_tool.call_id {
            return Err(AiError::Conflict);
        }
        let approval = self
            .verify_consumed_approval(adopted.approval_id, lease, completed.id(), provider_tool)
            .await?;
        let continuation = crate::AiAgentContinuation::from_persisted_results(
            adopted.pending_continuation.clone(),
            adopted.provider_result.reasoning_effort,
            std::slice::from_ref(completed),
            Vec::new(),
        )?;
        let protected_tool = completed.checkpoint_value().ok_or(AiError::EgressDenied)?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &adopted.scope)?;
        let (principal, policy) = self.current_policy(lease, &adopted.scope).await?;
        let rules = self
            .rule_resolver
            .resolve_rules(lease, &adopted.scope)
            .await?;
        if rules.rules().fingerprint() != adopted.rule_fingerprint
            || adopted.rule_usage.validate(&rules).is_err()
            || rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let checkpoint_id = Uuid::new_v4();
        let payload = json!({
            "formatVersion": 2,
            "checkpointKind": "supervised_tool_batch_persisted",
            "providerTurns": adopted.provider_turns,
            "totalToolCalls": adopted.total_tool_calls,
            "scope": adopted.scope,
            "ruleFingerprint": adopted.rule_fingerprint,
            "ruleUsage": adopted.rule_usage,
            "correlationId": adopted.correlation_id,
            "resultEgressRoute": adopted.result_egress_route.checkpoint_value(),
            "providerResult": adopted.provider_result_value,
            "completedTools": [protected_tool],
            "continuation": continuation.checkpoint_value(),
            "approvalId": adopted.approval_id.0,
            "approvalBindingHash": approval.binding_hash,
            "approvalActionPreviewHash": approval.action_preview_hash,
            "approvalPolicyVersion": approval.policy_version,
            "approvalAuthorizationStateDigest": approval.authorization_state_digest,
        });
        enforce_size(&payload, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: adopted.scope.clone(),
                },
                payload,
            )
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;
        self.reverify_supervised_authority(
            lease,
            SupervisedAuthorityExpectation {
                scope: &adopted.scope,
                principal: &principal,
                policy: &policy,
                rule_fingerprint: &adopted.rule_fingerprint,
                rule_usage: &adopted.rule_usage,
                tool_fingerprint: &provider_tool.tool_fingerprint,
            },
        )
        .await?;
        let provider_response_id = adopted
            .provider_result
            .provider_response_id
            .as_deref()
            .ok_or(AiError::Conflict)?;
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            checkpoint_id,
            "supervised_tool_batch_persisted",
            adopted.provider_result.provider_kind.as_str(),
            &adopted.provider_result.provider_model,
            Some(provider_response_id),
            adopted.provider_result.budget_reservation_id,
            &protected_state,
        )?;
        let renewed = self
            .run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: None,
                    id: checkpoint_id,
                    checkpoint_kind: "supervised_tool_batch_persisted".to_owned(),
                    provider_kind: adopted.provider_result.provider_kind.as_str().to_owned(),
                    provider_model: adopted.provider_result.provider_model.clone(),
                    provider_response_id: Some(provider_response_id.to_owned()),
                    retained_response_profile: None,
                    budget_reservation_id: adopted.provider_result.budget_reservation_id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: vec![PreparedCoordinatorCheckpointTool {
                        id: completed.id().0,
                        provider_call_id: provider_tool.call_id.clone(),
                        tool_id: provider_tool.tool_id.clone(),
                        result_egress_manifest_hash: manifest.stable_hash(),
                    }],
                },
            )
            .await?;
        Ok(AiProtectedSupervisedToolBatch {
            checkpoint_id,
            tool_call_id: completed.id(),
            lease: renewed,
            provider_turns: adopted.provider_turns,
            total_tool_calls: adopted.total_tool_calls,
            scope: adopted.scope,
            rule_fingerprint: adopted.rule_fingerprint,
            rule_usage: adopted.rule_usage,
        })
    }
}
