//! General checkpoint persistence and `AiAgentCheckpointWriter` implementation.

use std::collections::BTreeSet;

use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use super::payloads::CompletedToolCheckpointClass;
use super::service::OrmAiCoordinatorCheckpointService;
use super::support::{enforce_size, valid_reference, validate_session_binding};
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::orm_support::map_orm;
use crate::persistence::{AiSessionRecord, AiToolCallRecord};
use crate::{
    AiAgentCheckpointWriter, AiAgentContinuation, AiError, AiPersistedApplicationToolCall,
    AiProviderCallResult, AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiScope,
    AiToolResultEgressRoute, ContentProtectionContext,
};

impl OrmAiCoordinatorCheckpointService {
    #[allow(clippy::too_many_arguments)]
    async fn persist(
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
        checkpoint_kind: &str,
        completed_tools: &[AiPersistedApplicationToolCall],
        continuation: Option<&AiAgentContinuation>,
    ) -> Result<AiRunLease, AiError> {
        route.validate()?;
        if result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || provider_turns == 0
            || total_tool_calls < u32::try_from(result.tool_calls().len()).unwrap_or(u32::MAX)
            || !valid_reference(correlation_id)
            || scope.kind.trim().is_empty()
            || scope.id.trim().is_empty()
            || rules.target_scope() != scope
            || rule_usage.provider_calls() != u64::from(provider_turns)
        {
            return Err(AiError::Conflict);
        }
        let completed_class = match checkpoint_kind {
            "tool_batch_persisted" => Some(CompletedToolCheckpointClass::ReadOnly),
            "automatic_mutation_batch_persisted" => {
                Some(CompletedToolCheckpointClass::AutomaticMutation)
            }
            _ => None,
        };
        let completed_native =
            if checkpoint_kind == crate::orm_runs::native_checkpoints::COMPLETED_KIND {
                Some(
                    self.validate_completed_native_turn(
                        lease,
                        result,
                        scope,
                        route,
                        rules,
                        provider_turns,
                    )
                    .await?,
                )
            } else {
                None
            };
        let completed_tool_count = match checkpoint_kind {
            crate::orm_runs::native_checkpoints::COMPLETED_KIND
                if !completed_tools.is_empty()
                    && continuation.is_none()
                    && completed_tools.len() == result.tool_calls().len() =>
            {
                total_tool_calls
            }
            "provider_turn_persisted" if completed_tools.is_empty() && continuation.is_none() => {
                total_tool_calls
                    .checked_sub(u32::try_from(result.tool_calls().len()).unwrap_or(u32::MAX))
                    .ok_or(AiError::Conflict)?
            }
            "tool_batch_persisted" | "automatic_mutation_batch_persisted"
                if !completed_tools.is_empty()
                    && continuation.is_some()
                    && completed_tools.len() == result.tool_calls().len() =>
            {
                total_tool_calls
            }
            _ => return Err(AiError::Conflict),
        };
        if rule_usage.steps()
            != u64::from(provider_turns).saturating_add(u64::from(completed_tool_count))
        {
            return Err(AiError::Conflict);
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, scope)?;
        let (principal, policy) = self.current_policy(lease, scope).await?;
        let current_rules = self.rule_resolver.resolve_rules(lease, scope).await?;
        if current_rules.rules().fingerprint() != rules.fingerprint()
            || rule_usage.validate(&current_rules).is_err()
            || completed_class.is_some_and(|class| {
                let (maturity, approval) = class.rule_binding();
                result.tool_calls().iter().any(|tool| {
                    current_rules.rules().constrain_tool(
                        tool.tool_fingerprint(),
                        maturity,
                        approval,
                    ) != Some(approval)
                })
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let checkpoint_id = Uuid::new_v4();
        let mut protected_tool_values = Vec::with_capacity(completed_tools.len());
        let mut prepared_tools = Vec::with_capacity(completed_tools.len());
        let mut unique_ids = BTreeSet::new();
        let mut unique_provider_calls = BTreeSet::new();
        let mut unique_manifest_hashes = BTreeSet::new();
        for (expected, persisted) in result.tool_calls().iter().zip(completed_tools) {
            let manifest = persisted
                .egress_manifest()
                .filter(|manifest| {
                    route.matches_manifest(
                        manifest,
                        lease,
                        scope,
                        result.provider_kind().as_str(),
                        result.provider_model(),
                    ) && manifest.sources.len() == 1
                        && manifest.sources[0].kind == "application_tool_result"
                        && crate::tool_media::source_call_hint(&manifest.sources[0].reference)
                            == Some(persisted.id().0)
                })
                .ok_or(AiError::EgressDenied)?;
            if persisted.provider_call_id() != expected.call_id()
                || persisted.model_input().is_none_or(|input| {
                    !matches!(input, crate::ModelInputBlock::ToolResult {
                        call_id,
                        tool_id,
                        ..
                    } if call_id == expected.call_id() && tool_id == expected.tool_id().as_str())
                })
                || !unique_ids.insert(persisted.id())
                || !unique_provider_calls.insert(persisted.provider_call_id())
                || !unique_manifest_hashes.insert(manifest.stable_hash())
            {
                return Err(AiError::Conflict);
            }
            if let Some(class) = completed_class {
                let call = AiToolCallRecord::find_by_id(
                    self.run_service.custody_database(),
                    &persisted.id().0,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                if call.run_id != lease.run_id().0
                    || call.lease_generation != lease.lease_generation()
                    || call.provider_call_id != expected.call_id()
                    || call.tool_id != expected.tool_id().as_str()
                    || call.tool_fingerprint != expected.tool_fingerprint()
                    || call.risk != class.durable_risk()
                    || call.approval_id.is_some()
                    || !matches!(call.state.as_str(), "completed" | "execution_failed")
                    || call.completed_at.is_none()
                {
                    return Err(AiError::Conflict);
                }
            }
            protected_tool_values.push(persisted.checkpoint_value().ok_or(AiError::EgressDenied)?);
            prepared_tools.push(PreparedCoordinatorCheckpointTool {
                id: persisted.id().0,
                provider_call_id: expected.call_id().to_owned(),
                tool_id: expected.tool_id().as_str().to_owned(),
                result_egress_manifest_hash: manifest.stable_hash(),
            });
        }
        if let Some(continuation) = continuation {
            for transfer in continuation.replay_transfers() {
                if !route.matches_manifest(
                    transfer,
                    lease,
                    scope,
                    result.provider_kind().as_str(),
                    result.provider_model(),
                ) || transfer.sources.len() != 1
                    || transfer.sources[0].kind != "application_tool_result"
                    || crate::tool_media::source_call_hint(&transfer.sources[0].reference).is_none()
                    || !unique_manifest_hashes.insert(transfer.stable_hash())
                {
                    return Err(AiError::EgressDenied);
                }
            }
        }
        let mut payload = json!({
            "formatVersion": 2,
            "checkpointKind": checkpoint_kind,
            "providerTurns": provider_turns,
            "totalToolCalls": total_tool_calls,
            "scope": scope,
            "ruleFingerprint": rules.fingerprint(),
            "ruleUsage": rule_usage,
            "correlationId": correlation_id,
            "resultEgressRoute": route.checkpoint_value(),
            "providerResult": result.checkpoint_value(),
            "completedTools": protected_tool_values,
            "continuation": continuation.map(AiAgentContinuation::checkpoint_value),
        });
        if let Some(proof) = &completed_native {
            // Separate kind and ordered evidence are never adopted as pending calls.
            payload["nativeCompletedOutcomes"] = json!(proof.outcomes);
        }
        enforce_size(&payload, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                payload,
            )
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;

        let (current, current_policy) = self.current_policy(lease, scope).await?;
        let final_rules = self.rule_resolver.resolve_rules(lease, scope).await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != rules.fingerprint()
            || rule_usage.validate(&final_rules).is_err()
            || completed_class.is_some_and(|class| {
                let (maturity, approval) = class.rule_binding();
                result.tool_calls().iter().any(|tool| {
                    final_rules
                        .rules()
                        .constrain_tool(tool.tool_fingerprint(), maturity, approval)
                        != Some(approval)
                })
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            checkpoint_id,
            checkpoint_kind,
            result.provider_kind().as_str(),
            result.provider_model(),
            result.provider_response_id(),
            result.budget_reservation_id().0,
            &protected_state,
        )?;
        self.run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: completed_native.map(|proof| {
                        crate::orm_runs::PreparedNativeCheckpointBinding::Completed {
                            tool_versions: proof.tool_versions,
                        }
                    }),
                    id: checkpoint_id,
                    checkpoint_kind: checkpoint_kind.to_owned(),
                    provider_kind: result.provider_kind().as_str().to_owned(),
                    provider_model: result.provider_model().to_owned(),
                    provider_response_id: result.provider_response_id().map(str::to_owned),
                    retained_response_profile: result.retained_response_profile(),
                    budget_reservation_id: result.budget_reservation_id().0,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: prepared_tools,
                },
            )
            .await
    }
}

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
        self.persist(
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            if native {
                crate::orm_runs::native_checkpoints::COMPLETED_KIND
            } else {
                "provider_turn_persisted"
            },
            if native {
                result.interactive_tool_results()
            } else {
                &[]
            },
            None,
        )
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
        self.persist(
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            "tool_batch_persisted",
            completed_tools,
            Some(continuation),
        )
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
        self.persist(
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            CompletedToolCheckpointClass::AutomaticMutation.checkpoint_kind(),
            std::slice::from_ref(completed_tool),
            Some(continuation),
        )
        .await
    }
}
