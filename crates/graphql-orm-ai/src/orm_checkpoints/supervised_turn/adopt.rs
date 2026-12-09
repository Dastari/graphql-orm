//! Supervised provider-turn adoption entrypoint.

use graphql_orm::graphql::errors::OrmPublicError;

use super::validation::SupervisedAuthorityExpectation;
use crate::orm_checkpoints::native;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::validate_session_binding;
use crate::orm_checkpoints::types::AiAdoptedSupervisedProviderTurn;
use crate::orm_support::map_orm;
use crate::persistence::{AiNativeApprovalCandidateRecord, AiRunCheckpointRecord, AiSessionRecord};
use crate::{AiError, AiScope};

impl OrmAiCoordinatorCheckpointService {
    /// Reopens the exact provider turn behind one approved-wait claim.
    ///
    /// Ordinary turns require one provider-retained supervised mutation. An
    /// explicit native turn instead requires its distinct complete ordered
    /// callback proof and exact finalized candidate. The method rehydrates current authority,
    /// validates the protected checkpoint and committed provider budget,
    /// verifies the exact resume-claimed approval/tool linkage, and reapplies
    /// hierarchical rule limits. It does not consume the approval or execute
    /// the resolver.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing, non-provider-retained or
    /// unproven multi-call turns, malformed/tampered protected state, changed current
    /// authority/rules, expired or mismatched approval evidence, denied tool
    /// maturity, or persistence ambiguity.
    pub async fn adopt_supervised_provider_turn(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiAdoptedSupervisedProviderTurn, AiError> {
        let lease = claim.lease();
        if lease.state() != crate::AiRunState::WaitingTool {
            return Err(AiError::Conflict);
        }
        let checkpoint_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind == native::SOURCE_KIND
            || (checkpoint.checkpoint_kind == "approval_wait_parked"
                && AiNativeApprovalCandidateRecord::find_by_id(
                    self.run_service.custody_database(),
                    &claim.tool_call_id().0,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .is_some())
        {
            return self.adopt_native_provider_turn(claim).await;
        }
        let opened = self
            .open_supervised_turn_checkpoint(lease, &scope, &policy, checkpoint_id, &checkpoint)
            .await?;
        let provider_tool = opened
            .provider_result
            .tool_calls
            .first()
            .ok_or(AiError::Conflict)?;
        self.verify_claimed_tool_and_approval(claim, lease, &opened, provider_tool)
            .await?;
        let rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if rules.rules().fingerprint() != opened.rule_fingerprint
            || rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let rule_usage = opened.rule_usage.accept_tool_calls(1, &rules)?;
        self.reverify_supervised_authority(
            lease,
            SupervisedAuthorityExpectation {
                scope: &scope,
                principal: &principal,
                policy: &policy,
                rule_fingerprint: &opened.rule_fingerprint,
                rule_usage: &rule_usage,
                tool_fingerprint: &provider_tool.tool_fingerprint,
            },
        )
        .await?;
        Ok(AiAdoptedSupervisedProviderTurn {
            checkpoint_id,
            approval_id: claim.approval_id(),
            tool_call_id: claim.tool_call_id(),
            provider_turns: opened.provider_turns,
            total_tool_calls: opened.total_tool_calls,
            scope,
            correlation_id: opened.correlation_id,
            result_egress_route: opened.result_egress_route,
            provider_result: opened.provider_result,
            provider_result_value: opened.provider_result_value,
            pending_continuation: crate::ModelContinuation::ProviderResponse {
                response_id: opened.provider_response_id,
            },
            rule_fingerprint: opened.rule_fingerprint,
            rule_usage,
            native: None,
            native_source_checkpoint_id: None,
        })
    }
}
