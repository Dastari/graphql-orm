//! Native approval source checkpoint validation.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use super::support::validate_native_order;
use super::types::{
    NativeApprovalSource, NativeOutcomeKind, SOURCE_KIND, StoredPausedControlReceipt,
    ValidatedNativeSource,
};
use crate::orm_checkpoints::payloads::ProviderResultSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    canonical_json_hash, checkpoint_budget_matches, principal_reference_kind, valid_reference,
    validate_session_binding,
};
use crate::orm_native_approvals::{StoredNativeControlReceipt, native_receipt_hash};
use crate::orm_runs::PreparedCoordinatorCheckpointTool;
use crate::orm_support::map_orm;
use crate::orm_tools::NativeApprovalPreparation;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiBudgetReservationRecord, AiNativeApprovalCandidateRecord, AiRunStepRecord, AiSessionRecord,
    AiToolCallRecord,
};
use crate::{
    AiApprovalRule, AiContentProtectionPolicy, AiError, AiNativeToolControlKind, AiRunLease,
    AiToolResultEgressRoute, ContentProtectionContext, ModelInputBlock, ToolMaturity,
};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_source(
        &self,
        lease: &AiRunLease,
        source: &NativeApprovalSource,
        policy: &AiContentProtectionPolicy,
        candidate_state: &str,
        source_checkpoint: Option<Uuid>,
        completed: bool,
    ) -> Result<ValidatedNativeSource, AiError> {
        let provider: ProviderResultSnapshot =
            serde_json::from_value(source.provider_result.clone())
                .map_err(|_| AiError::Conflict)?;
        if source.format_version != 1
            || source.checkpoint_kind != SOURCE_KIND
            || source.provider_turns == 0
            || !valid_reference(&source.correlation_id)
            || source.rule_fingerprint.len() != 64
            || source.outcomes.is_empty()
            || source.outcomes.len() > 256
            || source.outcomes.len() != provider.tool_calls.len()
            || source.pending_call_index >= source.outcomes.len()
            || source.total_tool_calls
                < u32::try_from(source.outcomes.len()).map_err(|_| AiError::Conflict)?
            || source.rule_usage.provider_calls() != u64::from(source.provider_turns)
            || source.rule_usage.steps()
                != u64::from(source.provider_turns) + u64::from(source.total_tool_calls)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.lease_generation <= 0
            || provider.lease_generation > lease.lease_generation()
            || (candidate_state == "prepared"
                && (provider.attempt_id != lease.attempt_id()
                    || provider.lease_generation != lease.lease_generation()))
            || !(1..=2).contains(&provider.format_version)
            || provider
                .provider_response_id
                .as_deref()
                .is_none_or(|id| !valid_reference(id))
        {
            return Err(AiError::Conflict);
        }
        validate_native_order(
            source.pending_call_index,
            source.candidate_id,
            &provider.tool_calls,
            source.outcomes.iter().map(|outcome| {
                (
                    outcome.call_index,
                    outcome.tool_call_id,
                    outcome.provider_call_id.as_str(),
                    outcome.kind,
                    outcome.control_kind,
                )
            }),
        )?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &source.scope)?;
        let budget = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &provider.budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        if !checkpoint_budget_matches(
            &budget,
            lease,
            provider.attempt_id,
            provider.lease_generation,
            &source.scope,
            &principal_reference_kind(lease.principal_reference()),
            provider.provider_kind.as_str(),
            &provider.provider_model,
        ) || budget.reasoning_effort != provider.reasoning_effort.as_str()
        {
            return Err(AiError::Conflict);
        }
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(
            self.run_service.custody_database(),
            &source.candidate_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        if candidate.state != candidate_state
            || candidate.run_id != lease.run_id().0
            || candidate.attempt_id != provider.attempt_id
            || candidate.lease_generation != provider.lease_generation
            || candidate.budget_reservation_id != provider.budget_reservation_id
            || candidate.payload_purged_at.is_some()
            || candidate.control_receipt_hash.is_none()
            || candidate.control_egress_decision_id.is_none()
            || candidate.control_egress_manifest_hash.is_none()
            || (candidate_state == "prepared"
                && (candidate.final_approval_id.is_some()
                    || candidate.settled_checkpoint_id.is_some()))
            || (candidate_state == "finalized"
                && (candidate.final_approval_id.is_none()
                    || candidate.settled_checkpoint_id != source_checkpoint))
        {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_native_approval_candidates".to_owned(),
                    row_id: candidate.id.to_string(),
                    field: "protected_preparation".to_owned(),
                    scope: source.scope.clone(),
                },
                candidate
                    .protected_preparation
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let preparation: NativeApprovalPreparation =
            serde_json::from_value(opened).map_err(|_| AiError::Conflict)?;
        preparation.binding.validate(&preparation.preview)?;
        if preparation.context.scope != source.scope
            || preparation.context.tool_call_index != source.pending_call_index
            || preparation.context.provider_turn_index != source.provider_turns - 1
            || preparation.context.correlation_id != source.correlation_id
            || preparation.binding.tool_call_id.0 != candidate.id
            || preparation.binding.session_id != lease.session_id()
            || preparation.binding.stable_hash() != candidate.binding_hash
            || preparation.binding.preview_hash != candidate.preview_hash
            || !matches!(
                preparation.tool_maturity,
                ToolMaturity::AutonomousWrite | ToolMaturity::SupervisedWrite
            )
        {
            return Err(AiError::Conflict);
        }
        let rules = self
            .rule_resolver
            .resolve_rules(lease, &source.scope)
            .await?;
        if rules.rules().fingerprint() != source.rule_fingerprint
            || source.rule_usage.validate(&rules).is_err()
            || rules.rules().constrain_tool(
                &preparation.binding.tool_fingerprint,
                preparation.tool_maturity,
                AiApprovalRule::OneShot,
            ) != Some(AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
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
                        || (!completed && call.lease_generation != lease.lease_generation())))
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
                    != if candidate_state == "finalized"
                        && index == source.pending_call_index
                        && !completed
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
                    policy,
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
            let decision_id = match outcome.kind {
                NativeOutcomeKind::Application => {
                    if outcome.control_kind.is_some()
                        || index == source.pending_call_index
                        || !matches!(call.state.as_str(), "completed" | "execution_failed")
                        || call.completed_at.is_none()
                        || step.finished_at.is_none()
                        || call.approval_id.is_some()
                        || !matches!(
                            call.risk.as_str(),
                            "read_only" | "low_risk_write" | "non_idempotent_write"
                        )
                        || (index > source.pending_call_index && call.risk != "read_only")
                        || manifest.sources[0].kind != "application_tool_result"
                        || manifest.sources[0].reference
                            != self
                                .expected_application_source(lease, &source.scope, &call, output)
                                .await?
                        || call.result_egress_manifest_hash.as_deref()
                            != Some(manifest.stable_hash().as_str())
                    {
                        return Err(AiError::Conflict);
                    }
                    let retained = self
                        .open(
                            policy,
                            ContentProtectionContext {
                                entity: "graphql_orm_ai_tool_calls".to_owned(),
                                row_id: call.id.to_string(),
                                field: "protected_result".to_owned(),
                                scope: source.scope.clone(),
                            },
                            call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                        )
                        .await?;
                    if retained != *output {
                        return Err(AiError::Conflict);
                    }
                    let maturity = if call.risk == "read_only" {
                        ToolMaturity::ReadOnly
                    } else {
                        ToolMaturity::AutonomousWrite
                    };
                    if rules.rules().constrain_tool(
                        &call.tool_fingerprint,
                        maturity,
                        AiApprovalRule::None,
                    ) != Some(AiApprovalRule::None)
                    {
                        return Err(AiError::ReauthorizationFailed);
                    }
                    ordinary_tools.push(PreparedCoordinatorCheckpointTool {
                        id: call.id,
                        provider_call_id: call.provider_call_id,
                        tool_id: call.tool_id,
                        result_egress_manifest_hash: manifest.stable_hash(),
                    });
                    call.result_egress_decision_id.ok_or(AiError::Conflict)?
                }
                NativeOutcomeKind::FrameworkControl => {
                    let kind = outcome.control_kind.ok_or(AiError::Conflict)?;
                    if !kind.matches_persisted_model_value(output)
                        || manifest.sources[0].kind != "native_tool_control_receipt"
                        || manifest.sources[0].classification != crate::DataClassification::Internal
                        || manifest.sources[0].trust != crate::AiSourceTrust::TrustedRuntime
                    {
                        return Err(AiError::Conflict);
                    }
                    let receipt_binding = match kind {
                        AiNativeToolControlKind::ApprovalPending => {
                            json!({"providerCallId":call.provider_call_id,"toolId":call.tool_id,"output":output})
                        }
                        AiNativeToolControlKind::ConsequentialCallsPaused => {
                            serde_json::to_value(&outcome.model_input)
                                .map_err(|_| AiError::Conflict)?
                        }
                    };
                    let expected_source =
                        format!("v1:{}:{}", call.id, native_receipt_hash(&receipt_binding)?);
                    if manifest.sources[0].reference != expected_source
                        || manifest.estimated_bytes
                            != u64::try_from(
                                serde_json::to_vec(&receipt_binding)
                                    .map_err(|_| AiError::Conflict)?
                                    .len(),
                            )
                            .map_err(|_| AiError::Conflict)?
                    {
                        return Err(AiError::Conflict);
                    }
                    let (entity, field, protected, expected_hash, decision_id) = match kind {
                        AiNativeToolControlKind::ApprovalPending => {
                            if index != source.pending_call_index
                                || call.id != candidate.id
                                || (!completed
                                    && !matches!(
                                        (
                                            candidate_state,
                                            ToolCallState::from_persisted(&call.state)
                                        ),
                                        ("prepared", Some(ToolCallState::ApprovalPrepared))
                                            | ("finalized", Some(ToolCallState::WaitingApproval))
                                    ))
                                || (completed
                                    && !matches!(
                                        call.state.as_str(),
                                        "completed" | "execution_failed"
                                    ))
                                || call.argument_hash != preparation.binding.argument_hash
                                || call.tool_fingerprint != preparation.binding.tool_fingerprint
                                || candidate.control_egress_manifest_hash.as_deref()
                                    != Some(manifest.stable_hash().as_str())
                            {
                                return Err(AiError::Conflict);
                            }
                            (
                                "graphql_orm_ai_native_approval_candidates",
                                "protected_control_receipt",
                                candidate.protected_control_receipt.as_ref(),
                                candidate.control_receipt_hash.as_deref(),
                                candidate.control_egress_decision_id,
                            )
                        }
                        AiNativeToolControlKind::ConsequentialCallsPaused => {
                            if index <= source.pending_call_index
                                || call.state != "control_blocked"
                                || call.completed_at.is_none()
                                || step.finished_at.is_none()
                                || call.approval_id.is_some()
                            {
                                return Err(AiError::Conflict);
                            }
                            (
                                "graphql_orm_ai_tool_calls",
                                "protected_result",
                                call.protected_result.as_ref(),
                                None,
                                call.result_egress_decision_id,
                            )
                        }
                    };
                    let stored_value = self
                        .open(
                            policy,
                            ContentProtectionContext {
                                entity: entity.to_owned(),
                                row_id: call.id.to_string(),
                                field: field.to_owned(),
                                scope: source.scope.clone(),
                            },
                            protected.ok_or(AiError::Conflict)?,
                        )
                        .await?;
                    if expected_hash.is_some_and(|hash| {
                        native_receipt_hash(&stored_value).map_or(true, |actual| actual != hash)
                    }) {
                        return Err(AiError::Conflict);
                    }
                    match kind {
                        AiNativeToolControlKind::ApprovalPending => {
                            let stored: StoredNativeControlReceipt =
                                serde_json::from_value(stored_value)
                                    .map_err(|_| AiError::Conflict)?;
                            if stored.format_version != 1
                                || stored.provider_call_id != call.provider_call_id
                                || stored.tool_id != call.tool_id
                                || stored.egress_manifest != *manifest
                                || Some(stored.egress_decision_id) != decision_id
                            {
                                return Err(AiError::Conflict);
                            }
                        }
                        AiNativeToolControlKind::ConsequentialCallsPaused => {
                            let stored: StoredPausedControlReceipt =
                                serde_json::from_value(stored_value)
                                    .map_err(|_| AiError::Conflict)?;
                            if stored.format_version != 1
                                || stored.kind != "ConsequentialCallsPaused"
                                || stored.pending_tool_call_id != candidate.id
                                || stored.model_input != outcome.model_input
                                || stored.egress_manifest != *manifest
                                || Some(stored.egress_decision_id) != decision_id
                            {
                                return Err(AiError::Conflict);
                            }
                        }
                    }
                    decision_id.ok_or(AiError::Conflict)?
                }
            };
            self.validate_native_egress(lease, &source.scope, manifest, decision_id)
                .await?;
        }
        Ok(ValidatedNativeSource {
            provider,
            candidate,
            preparation,
            ordinary_tools,
        })
    }
}
