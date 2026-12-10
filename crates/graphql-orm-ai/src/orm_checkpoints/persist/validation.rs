//! Request envelope, checkpoint-kind, native completion, and usage-count
//! validation for general checkpoint persistence.

use uuid::Uuid;

use crate::orm_checkpoints::payloads::CompletedToolCheckpointClass;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::valid_reference;
use crate::{
    AiAgentContinuation, AiError, AiPersistedApplicationToolCall, AiProviderCallResult,
    AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

pub(super) struct PersistCheckpointRequest<'a> {
    pub(super) lease: &'a AiRunLease,
    pub(super) result: &'a AiProviderCallResult,
    pub(super) scope: &'a AiScope,
    pub(super) correlation_id: &'a str,
    pub(super) route: &'a AiToolResultEgressRoute,
    pub(super) rules: &'a AiResolvedRuleSet,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) checkpoint_kind: &'a str,
    pub(super) completed_tools: &'a [AiPersistedApplicationToolCall],
    pub(super) continuation: Option<&'a AiAgentContinuation>,
}

pub(super) struct ValidatedNativeCompletion {
    pub(super) outcomes: Vec<serde_json::Value>,
    pub(super) tool_versions: Vec<(Uuid, i64, i64)>,
}

pub(super) struct ValidatedPersistRequest {
    pub(super) completed_class: Option<CompletedToolCheckpointClass>,
    pub(super) completed_native: Option<ValidatedNativeCompletion>,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_persist_request(
        &self,
        request: &PersistCheckpointRequest<'_>,
    ) -> Result<ValidatedPersistRequest, AiError> {
        request.route.validate()?;
        if request.result.session_id() != request.lease.session_id()
            || request.result.run_id() != request.lease.run_id()
            || request.result.attempt_id() != request.lease.attempt_id()
            || request.result.lease_generation() != request.lease.lease_generation()
            || request.provider_turns == 0
            || request.total_tool_calls
                < u32::try_from(request.result.tool_calls().len()).unwrap_or(u32::MAX)
            || !valid_reference(request.correlation_id)
            || request.scope.kind.trim().is_empty()
            || request.scope.id.trim().is_empty()
            || request.rules.target_scope() != request.scope
            || request.rule_usage.provider_calls() != u64::from(request.provider_turns)
        {
            return Err(AiError::Conflict);
        }
        let completed_class = match request.checkpoint_kind {
            "tool_batch_persisted" => Some(CompletedToolCheckpointClass::ReadOnly),
            "automatic_mutation_batch_persisted" => {
                Some(CompletedToolCheckpointClass::AutomaticMutation)
            }
            _ => None,
        };
        let completed_native =
            if request.checkpoint_kind == crate::orm_runs::native_checkpoints::COMPLETED_KIND {
                let proof = self
                    .validate_completed_native_turn(
                        request.lease,
                        request.result,
                        request.scope,
                        request.route,
                        request.rules,
                        request.provider_turns,
                    )
                    .await?;
                Some(ValidatedNativeCompletion {
                    outcomes: proof.outcomes,
                    tool_versions: proof.tool_versions,
                })
            } else {
                None
            };
        let completed_tool_count = match request.checkpoint_kind {
            crate::orm_runs::native_checkpoints::COMPLETED_KIND
                if !request.completed_tools.is_empty()
                    && request.continuation.is_none()
                    && request.completed_tools.len() == request.result.tool_calls().len() =>
            {
                request.total_tool_calls
            }
            "provider_turn_persisted"
                if request.completed_tools.is_empty() && request.continuation.is_none() =>
            {
                request
                    .total_tool_calls
                    .checked_sub(
                        u32::try_from(request.result.tool_calls().len()).unwrap_or(u32::MAX),
                    )
                    .ok_or(AiError::Conflict)?
            }
            "tool_batch_persisted" | "automatic_mutation_batch_persisted"
                if !request.completed_tools.is_empty()
                    && request.continuation.is_some()
                    && request.completed_tools.len() == request.result.tool_calls().len() =>
            {
                request.total_tool_calls
            }
            _ => return Err(AiError::Conflict),
        };
        if request.rule_usage.steps()
            != u64::from(request.provider_turns).saturating_add(u64::from(completed_tool_count))
        {
            return Err(AiError::Conflict);
        }
        Ok(ValidatedPersistRequest {
            completed_class,
            completed_native,
        })
    }
}
