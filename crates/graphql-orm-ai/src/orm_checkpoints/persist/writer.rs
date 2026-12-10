//! `AiAgentCheckpointWriter` trait entrypoints for general checkpoint
//! persistence.

use async_trait::async_trait;

use super::validation::PersistCheckpointRequest;
use crate::orm_checkpoints::payloads::CompletedToolCheckpointClass;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::{
    AiAgentCheckpointWriter, AiAgentContinuation, AiError, AiPersistedApplicationToolCall,
    AiProviderCallResult, AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiScope,
    AiToolResultEgressRoute,
};

#[async_trait]
impl AiAgentCheckpointWriter for OrmAiCoordinatorCheckpointService {
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        // Native callbacks have already executed. Never serialize them using the
        // ordinary provider-turn kind, whose tool calls are still pending work.
        let native = !result.interactive_tool_results().is_empty()
            || !result.native_control_receipts().is_empty();
        self.persist(PersistCheckpointRequest {
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            checkpoint_kind: if native {
                crate::orm_runs::native_checkpoints::COMPLETED_KIND
            } else {
                "provider_turn_persisted"
            },
            completed_tools: if native {
                result.interactive_tool_results()
            } else {
                &[]
            },
            continuation: None,
        })
        .await
    }

    async fn persist_tool_batch(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        completed_tools: &[AiPersistedApplicationToolCall],
        continuation: &AiAgentContinuation,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        self.persist(PersistCheckpointRequest {
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            checkpoint_kind: "tool_batch_persisted",
            completed_tools,
            continuation: Some(continuation),
        })
        .await
    }

    async fn persist_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        completed_tool: &AiPersistedApplicationToolCall,
        continuation: &AiAgentContinuation,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        if result.tool_calls().len() != 1 {
            return Err(AiError::Conflict);
        }
        self.persist(PersistCheckpointRequest {
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            checkpoint_kind: CompletedToolCheckpointClass::AutomaticMutation.checkpoint_kind(),
            completed_tools: std::slice::from_ref(completed_tool),
            continuation: Some(continuation),
        })
        .await
    }
}
