//! Payload, provider-result, continuation, egress-route, and application-source
//! validation for persisted supervised tool batches.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::envelope::OpenedSupervisedBatch;
use crate::orm_checkpoints::payloads::{ProviderToolSnapshot, ToolResultSnapshot};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::valid_reference;
use crate::orm_support::map_orm;
use crate::persistence::AiToolCallRecord;
use crate::{
    AiAgentContinuation, AiError, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
    ModelInputBlock,
};

pub(super) struct VerifiedSupervisedBatch {
    pub(super) lease_generation: i64,
    pub(super) provider_response_id: String,
    pub(super) budget_reservation_id: Uuid,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) correlation_id: String,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) approval_id: Uuid,
    pub(super) approval_binding_hash: String,
    pub(super) approval_action_preview_hash: String,
    pub(super) approval_policy_version: String,
    pub(super) approval_authorization_state_digest: String,
    pub(super) provider_tool: ProviderToolSnapshot,
    pub(super) completed_tool: ToolResultSnapshot,
    pub(super) continuation: AiAgentContinuation,
    pub(super) call: AiToolCallRecord,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_supervised_batch_continuation(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        opened: OpenedSupervisedBatch,
    ) -> Result<VerifiedSupervisedBatch, AiError> {
        let OpenedSupervisedBatch {
            attempt_id,
            lease_generation,
            provider_response_id,
            budget_reservation_id,
            reservation,
            payload,
        } = opened;
        if payload.format_version != 2
            || payload.checkpoint_kind != "supervised_tool_batch_persisted"
            || payload.scope != *scope
            || payload.rule_fingerprint.len() != 64
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || payload.completed_tools.len() != 1
            || !valid_reference(&payload.correlation_id)
            || payload.approval_binding_hash.len() != 64
            || payload.approval_action_preview_hash.len() != 64
            || payload.approval_policy_version.trim().is_empty()
            || payload
                .approval_authorization_state_digest
                .trim()
                .is_empty()
            || payload.rule_usage.provider_calls() != u64::from(payload.provider_turns)
            || payload.rule_usage.steps()
                != u64::from(payload.provider_turns)
                    .saturating_add(u64::from(payload.total_tool_calls))
        {
            return Err(AiError::Conflict);
        }
        let provider = &payload.provider_result;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        if !(1..=2).contains(&provider.format_version)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.attempt_id != attempt_id
            || provider.lease_generation != lease_generation
            || provider.provider_kind.as_str() != reservation.provider_kind
            || provider.provider_model != reservation.provider_model
            || provider.reasoning_effort.as_str() != reservation.reasoning_effort
            || provider.provider_response_id.as_deref() != Some(provider_response_id.as_str())
            || provider.budget_reservation_id != budget_reservation_id
            || provider.tool_calls.len() != 1
            || provider
                .previous_response_id
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
            || !valid_reference(&provider_tool.call_id)
            || provider_tool.tool_id.trim().is_empty()
            || provider_tool.tool_fingerprint.len() != 64
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        let continuation = AiAgentContinuation::from_checkpoint_value(payload.continuation)?;
        let tool = payload.completed_tools.first().ok_or(AiError::Conflict)?;
        let input = continuation.input().first().ok_or(AiError::Conflict)?;
        let transfer = continuation.transfers().first().ok_or(AiError::Conflict)?;
        let ModelInputBlock::ToolResult {
            call_id,
            tool_id,
            output,
        } = input
        else {
            return Err(AiError::Conflict);
        };
        if continuation.provider_response_id() != Some(provider_response_id.as_str())
            || continuation.input().len() != 1
            || continuation.transfers().len() != 1
            || !continuation.replay_transfers().is_empty()
            || continuation.stateless_evidence()?.is_some()
            || tool.provider_call_id != provider_tool.call_id
            || tool.model_input != *input
            || tool.egress_manifest != *transfer
            || call_id != &provider_tool.call_id
            || tool_id != &provider_tool.tool_id
            || !route.matches_manifest(
                transfer,
                lease,
                scope,
                &reservation.provider_kind,
                &reservation.provider_model,
            )
            || transfer.sources.len() != 1
            || transfer.sources[0].kind != "application_tool_result"
            || crate::tool_media::source_call_hint(&transfer.sources[0].reference) != Some(tool.id)
        {
            return Err(AiError::EgressDenied);
        }
        let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if transfer.sources[0].reference
            != self
                .expected_application_source(lease, scope, &call, output)
                .await?
        {
            return Err(AiError::EgressDenied);
        }
        let provider_tool = payload
            .provider_result
            .tool_calls
            .into_iter()
            .next()
            .ok_or(AiError::Conflict)?;
        let completed_tool = payload
            .completed_tools
            .into_iter()
            .next()
            .ok_or(AiError::Conflict)?;
        Ok(VerifiedSupervisedBatch {
            lease_generation,
            provider_response_id,
            budget_reservation_id,
            provider_kind: reservation.provider_kind,
            provider_model: reservation.provider_model,
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            correlation_id: payload.correlation_id,
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
            approval_id: payload.approval_id,
            approval_binding_hash: payload.approval_binding_hash,
            approval_action_preview_hash: payload.approval_action_preview_hash,
            approval_policy_version: payload.approval_policy_version,
            approval_authorization_state_digest: payload.approval_authorization_state_digest,
            provider_tool,
            completed_tool,
            continuation,
            call,
        })
    }
}
