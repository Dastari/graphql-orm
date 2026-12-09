//! Approval candidate record, preparation binding, and one-shot rule validation.

use graphql_orm::graphql::errors::OrmPublicError;

use super::entrypoint::NativeSourceValidationContext;
use crate::orm_checkpoints::payloads::ProviderResultSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_support::map_orm;
use crate::orm_tools::NativeApprovalPreparation;
use crate::persistence::AiNativeApprovalCandidateRecord;
use crate::{
    AiAgentRuleResolution, AiApprovalRule, AiError, ContentProtectionContext, ToolMaturity,
};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_source_candidate(
        &self,
        ctx: &NativeSourceValidationContext<'_>,
        provider: &ProviderResultSnapshot,
    ) -> Result<
        (
            AiNativeApprovalCandidateRecord,
            NativeApprovalPreparation,
            AiAgentRuleResolution,
        ),
        AiError,
    > {
        let lease = ctx.lease;
        let source = ctx.source;
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(
            self.run_service.custody_database(),
            &source.candidate_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        if candidate.state != ctx.candidate_state
            || candidate.run_id != lease.run_id().0
            || candidate.attempt_id != provider.attempt_id
            || candidate.lease_generation != provider.lease_generation
            || candidate.budget_reservation_id != provider.budget_reservation_id
            || candidate.payload_purged_at.is_some()
            || candidate.control_receipt_hash.is_none()
            || candidate.control_egress_decision_id.is_none()
            || candidate.control_egress_manifest_hash.is_none()
            || (ctx.candidate_state == "prepared"
                && (candidate.final_approval_id.is_some()
                    || candidate.settled_checkpoint_id.is_some()))
            || (ctx.candidate_state == "finalized"
                && (candidate.final_approval_id.is_none()
                    || candidate.settled_checkpoint_id != ctx.source_checkpoint))
        {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                ctx.policy,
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
        Ok((candidate, preparation, rules))
    }
}
