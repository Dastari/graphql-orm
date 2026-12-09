//! Per-outcome tool-call, run-step, argument, egress-route, and application-result validation.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::super::types::NativeOutcomeKind;
use super::entrypoint::{NativeOutcomeInputs, NativeSourceValidationContext};
use crate::orm_checkpoints::payloads::ProviderResultSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{canonical_json_hash, valid_reference};
use crate::orm_runs::PreparedCoordinatorCheckpointTool;
use crate::orm_support::map_orm;
use crate::orm_tools::NativeApprovalPreparation;
use crate::persistence::{AiNativeApprovalCandidateRecord, AiRunStepRecord, AiToolCallRecord};
use crate::{
    AiAgentRuleResolution, AiApprovalRule, AiError, AiToolResultEgressRoute,
    ContentProtectionContext, ModelInputBlock, ToolMaturity,
};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_source_outcomes(
        &self,
        ctx: &NativeSourceValidationContext<'_>,
        provider: &ProviderResultSnapshot,
        candidate: &AiNativeApprovalCandidateRecord,
        preparation: &NativeApprovalPreparation,
        rules: &AiAgentRuleResolution,
    ) -> Result<Vec<PreparedCoordinatorCheckpointTool>, AiError> {
        let lease = ctx.lease;
        let source = ctx.source;
        let route =
            AiToolResultEgressRoute::from_checkpoint_value(source.result_egress_route.clone())?;
        let mut ids = BTreeSet::new();
        let mut provider_ids = BTreeSet::new();
        let mut ordinary_tools = Vec::new();
        for (index, (outcome, requested)) in
            source.outcomes.iter().zip(&provider.tool_calls).enumerate()
        {
            if outcome.format_version != 1
                || outcome.call_index != index
                || outcome.provider_call_id != requested.call_id
                || !ids.insert(outcome.tool_call_id)
                || !provider_ids.insert(&outcome.provider_call_id)
                || !valid_reference(&requested.call_id)
                || requested.tool_fingerprint.len() != 64
            {
                return Err(AiError::Conflict);
            }
            let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = &outcome.model_input
            else {
                return Err(AiError::Conflict);
            };
            if call_id != &requested.call_id || tool_id != &requested.tool_id {
                return Err(AiError::Conflict);
            }
            let call = AiToolCallRecord::find_by_id(
                self.run_service.custody_database(),
                &outcome.tool_call_id,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
            let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &call.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
            if call.run_id != provider.run_id
                || call.payload_purged_at.is_some()
                || step.step_kind != "application_tool"
                || (index != source.pending_call_index
                    && call.lease_generation != provider.lease_generation)
                || (index == source.pending_call_index
                    && (call.lease_generation < provider.lease_generation
                        || call.lease_generation > lease.lease_generation()
                        || (!ctx.completed && call.lease_generation != lease.lease_generation())))
                || call.provider_kind.as_deref() != Some(provider.provider_kind.as_str())
                || call.provider_model.as_deref() != Some(provider.provider_model.as_str())
                || call.provider_response_id != provider.provider_response_id
                || call.budget_reservation_id != Some(provider.budget_reservation_id)
                || call.provider_call_id != requested.call_id
                || call.tool_id != requested.tool_id
                || call.tool_fingerprint != requested.tool_fingerprint
                || call.tool_call_index != i64::try_from(index).map_err(|_| AiError::Conflict)?
                || call.provider_turn_index != i64::from(source.provider_turns - 1)
                || call.argument_hash != canonical_json_hash(&requested.arguments)?
                || step.run_id != call.run_id
                || step.lease_generation != call.lease_generation
                || step.state
                    != if ctx.candidate_state == "finalized"
                        && index == source.pending_call_index
                        && !ctx.completed
                    {
                        "running"
                    } else {
                        call.state.as_str()
                    }
            {
                return Err(AiError::Conflict);
            }
            let arguments = self
                .open(
                    ctx.policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: call.id.to_string(),
                        field: "protected_arguments".to_owned(),
                        scope: source.scope.clone(),
                    },
                    call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            if arguments != requested.arguments {
                return Err(AiError::Conflict);
            }
            let manifest = &outcome.egress_manifest;
            if !route.matches_manifest(
                manifest,
                lease,
                &source.scope,
                provider.provider_kind.as_str(),
                &provider.provider_model,
            ) || manifest.sources.len() != 1
                || manifest.capability != crate::AiEgressCapability::ToolResult
            {
                return Err(AiError::EgressDenied);
            }
            let input = NativeOutcomeInputs {
                index,
                outcome,
                output,
                step: &step,
            };
            let decision_id = match outcome.kind {
                NativeOutcomeKind::Application => {
                    let (prepared, decision_id) = self
                        .validate_native_application_outcome(ctx, rules, &input, call)
                        .await?;
                    ordinary_tools.push(prepared);
                    decision_id
                }
                NativeOutcomeKind::FrameworkControl => {
                    self.validate_native_control_outcome(ctx, candidate, preparation, &input, &call)
                        .await?
                }
            };
            self.validate_native_egress(lease, &source.scope, manifest, decision_id)
                .await?;
        }
        Ok(ordinary_tools)
    }

    async fn validate_native_application_outcome(
        &self,
        ctx: &NativeSourceValidationContext<'_>,
        rules: &AiAgentRuleResolution,
        input: &NativeOutcomeInputs<'_>,
        call: AiToolCallRecord,
    ) -> Result<(PreparedCoordinatorCheckpointTool, Uuid), AiError> {
        let source = ctx.source;
        let outcome = input.outcome;
        let manifest = &outcome.egress_manifest;
        if outcome.control_kind.is_some()
            || input.index == source.pending_call_index
            || !matches!(call.state.as_str(), "completed" | "execution_failed")
            || call.completed_at.is_none()
            || input.step.finished_at.is_none()
            || call.approval_id.is_some()
            || !matches!(
                call.risk.as_str(),
                "read_only" | "low_risk_write" | "non_idempotent_write"
            )
            || (input.index > source.pending_call_index && call.risk != "read_only")
            || manifest.sources[0].kind != "application_tool_result"
            || manifest.sources[0].reference
                != self
                    .expected_application_source(ctx.lease, &source.scope, &call, input.output)
                    .await?
            || call.result_egress_manifest_hash.as_deref() != Some(manifest.stable_hash().as_str())
        {
            return Err(AiError::Conflict);
        }
        let retained = self
            .open(
                ctx.policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: call.id.to_string(),
                    field: "protected_result".to_owned(),
                    scope: source.scope.clone(),
                },
                call.protected_result.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        if retained != *input.output {
            return Err(AiError::Conflict);
        }
        let maturity = if call.risk == "read_only" {
            ToolMaturity::ReadOnly
        } else {
            ToolMaturity::AutonomousWrite
        };
        if rules
            .rules()
            .constrain_tool(&call.tool_fingerprint, maturity, AiApprovalRule::None)
            != Some(AiApprovalRule::None)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let prepared = PreparedCoordinatorCheckpointTool {
            id: call.id,
            provider_call_id: call.provider_call_id,
            tool_id: call.tool_id,
            result_egress_manifest_hash: manifest.stable_hash(),
        };
        let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
        Ok((prepared, decision_id))
    }
}
