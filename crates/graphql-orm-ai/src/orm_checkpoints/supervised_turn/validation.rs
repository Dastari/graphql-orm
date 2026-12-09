//! Approval/tool linkage validation and current-authority reauthorization for
//! supervised provider turns and post-mutation tool batches.

use agql_auth::ResolvedPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;

use super::envelope::OpenedSupervisedTurn;
use crate::orm_checkpoints::payloads::ProviderToolSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::canonical_json_hash;
use crate::orm_support::map_orm;
use crate::persisted_state::ToolCallState;
use crate::persistence::{AiApprovalRecord, AiToolCallRecord};
use crate::{
    AiApprovalId, AiContentProtectionPolicy, AiError, AiRuleRunUsage, AiRunLease, AiScope,
    AiToolCallId,
};

pub(super) struct SupervisedAuthorityExpectation<'a> {
    pub(super) scope: &'a AiScope,
    pub(super) principal: &'a ResolvedPrincipal,
    pub(super) policy: &'a AiContentProtectionPolicy,
    pub(super) rule_fingerprint: &'a str,
    pub(super) rule_usage: &'a AiRuleRunUsage,
    pub(super) tool_fingerprint: &'a str,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_claimed_tool_and_approval(
        &self,
        claim: &crate::AiApprovedRunClaim,
        lease: &AiRunLease,
        opened: &OpenedSupervisedTurn,
        provider_tool: &ProviderToolSnapshot,
    ) -> Result<(), AiError> {
        let call = AiToolCallRecord::find_by_id(
            self.run_service.custody_database(),
            &claim.tool_call_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let approval = AiApprovalRecord::find_by_id(
            self.run_service.custody_database(),
            &claim.approval_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let expected_turn_index = i64::from(
            opened
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        let now = self.clock.now().unix_timestamp();
        if call.run_id != lease.run_id().0
            || call.lease_generation != lease.lease_generation()
            || call.provider_call_id != provider_tool.call_id
            || call.provider_kind.as_deref() != Some(opened.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(opened.provider_model.as_str())
            || call.provider_response_id.as_deref() != Some(opened.provider_response_id.as_str())
            || call.budget_reservation_id != Some(opened.budget_reservation_id)
            || call.provider_turn_index != expected_turn_index
            || call.tool_call_index != 0
            || call.tool_id != provider_tool.tool_id
            || call.tool_fingerprint != provider_tool.tool_fingerprint
            || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
            || !matches!(
                call.risk.as_str(),
                "low_risk_write" | "non_idempotent_write" | "high_impact"
            )
            || call.state != ToolCallState::WaitingApproval.as_str()
            || call.approval_id != Some(approval.id)
            || call.completed_at.is_some()
            || call.protected_result.is_some()
            || approval.id != claim.approval_id().0
            || approval.tool_call_id != call.id
            || approval.session_id != lease.session_id().0
            || approval.argument_hash != call.argument_hash
            || approval.tool_fingerprint != call.tool_fingerprint
            || approval.state != "resume_claimed"
            || approval.maximum_uses != 1
            || approval.consumed_uses != 0
            || approval.consumed_at.is_some()
            || approval.decided_at.is_none()
            || approval
                .approver_subject
                .as_deref()
                .is_none_or(str::is_empty)
            || approval.expires_at <= now
            || approval.principal_reference_fingerprint
                != crate::AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }

    pub(super) async fn verify_consumed_approval(
        &self,
        approval_id: AiApprovalId,
        lease: &AiRunLease,
        completed_id: AiToolCallId,
        provider_tool: &ProviderToolSnapshot,
    ) -> Result<AiApprovalRecord, AiError> {
        let approval =
            AiApprovalRecord::find_by_id(self.run_service.custody_database(), &approval_id.0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if approval.tool_call_id != completed_id.0
            || approval.session_id != lease.session_id().0
            || approval.argument_hash != canonical_json_hash(&provider_tool.arguments)?
            || approval.tool_fingerprint != provider_tool.tool_fingerprint
            || approval.state != "consumed"
            || approval.maximum_uses != 1
            || approval.consumed_uses != 1
            || approval.consumed_at.is_none()
            || approval.binding_hash.len() != 64
            || approval.action_preview_hash.len() != 64
            || approval.policy_version.trim().is_empty()
            || approval.authorization_state_digest.trim().is_empty()
        {
            return Err(AiError::Conflict);
        }
        Ok(approval)
    }

    pub(super) async fn reverify_supervised_authority(
        &self,
        lease: &AiRunLease,
        expected: SupervisedAuthorityExpectation<'_>,
    ) -> Result<(), AiError> {
        let (current, current_policy) = self.current_policy(lease, expected.scope).await?;
        let final_rules = self
            .rule_resolver
            .resolve_rules(lease, expected.scope)
            .await?;
        if current_policy != *expected.policy
            || expected.principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != expected.rule_fingerprint
            || expected.rule_usage.validate(&final_rules).is_err()
            || final_rules.rules().constrain_tool(
                expected.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }
}
