//! Native approval provider-turn adoption from parked wait and source checkpoints.

use graphql_orm::graphql::errors::OrmPublicError;

use super::support::validate_native_approval;
use super::types::{NativeApprovalSource, NativeParkedWait, SOURCE_KIND};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::types::AiAdoptedSupervisedProviderTurn;
use crate::orm_support::map_orm;
use crate::persistence::{AiApprovalRecord, AiSessionRecord, AiToolCallRecord};
use crate::{AiError, AiScope, AiToolResultEgressRoute};

impl OrmAiCoordinatorCheckpointService {
    pub(in crate::orm_checkpoints) async fn adopt_native_provider_turn(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiAdoptedSupervisedProviderTurn, AiError> {
        let lease = claim.lease();
        if lease.state() != crate::AiRunState::WaitingTool {
            return Err(AiError::Conflict);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let scope = AiScope {
            kind: session.scope_kind,
            id: session.scope_id,
            tenant_id: session.tenant_id,
        };
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let parked_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
        let (parked_row, parked_value) = self
            .open_native_checkpoint(lease, parked_id, "approval_wait_parked", &scope, &policy)
            .await?;
        let parked: NativeParkedWait =
            serde_json::from_value(parked_value).map_err(|_| AiError::Conflict)?;
        let id = parked.source_checkpoint_id;
        let (checkpoint, clear) = self
            .open_native_checkpoint(lease, id, SOURCE_KIND, &scope, &policy)
            .await?;
        if parked.format_version != 1
            || parked.kind != "approval_wait_parked"
            || parked.approval_id != claim.approval_id().0
            || parked.tool_call_id != claim.tool_call_id().0
            || parked.source_checkpoint_fingerprint != checkpoint.checkpoint_hash
            || parked_row.attempt_id != checkpoint.attempt_id
            || parked_row.lease_generation != checkpoint.lease_generation
            || parked_row.provider_response_id != checkpoint.provider_response_id
            || parked_row.budget_reservation_id != checkpoint.budget_reservation_id
            || checkpoint.lease_generation.checked_add(1) != Some(lease.lease_generation())
            || checkpoint.attempt_id == lease.attempt_id()
        {
            return Err(AiError::Conflict);
        }
        let binding = crate::orm_provider_session::AiProviderSessionBindingRecord::find_by_id(
            self.run_service.custody_database(),
            &parked.provider_session_binding_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        if binding.session_id != lease.session_id().0
            || binding.claimed_run_id != Some(lease.run_id().0)
            || binding.state != "parked_wait"
            || binding.parked_wait_kind.as_deref() != Some("approval")
            || binding.parked_wait_id != Some(claim.approval_id().0)
            || binding.park_generation != parked.provider_session_park_generation
            || binding.parked_source_checkpoint_id != Some(id)
            || binding.parked_source_checkpoint_fingerprint.as_deref()
                != Some(checkpoint.checkpoint_hash.as_str())
            || binding.parked_checkpoint_id != Some(parked_id)
            || binding.parked_checkpoint_fingerprint.as_deref()
                != Some(parked_row.checkpoint_hash.as_str())
            || binding.parked_continuation_fingerprint.as_deref()
                != Some(parked.provider_session_continuation_fingerprint.as_str())
            || binding.parked_confirmed_at.is_none()
            || binding
                .parked_expires_at
                .is_none_or(|expiry| expiry <= self.clock.now().unix_timestamp())
        {
            return Err(AiError::Conflict);
        }
        let source: NativeApprovalSource =
            serde_json::from_value(clear).map_err(|_| AiError::Conflict)?;
        if source.scope != scope || source.candidate_id != claim.tool_call_id().0 {
            return Err(AiError::Conflict);
        }
        let proof = self
            .validate_native_source(lease, &source, &policy, "finalized", Some(id), false)
            .await?;
        if proof.provider.attempt_id != checkpoint.attempt_id
            || proof.provider.lease_generation != checkpoint.lease_generation
            || proof.provider.budget_reservation_id
                != checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?
            || proof.provider.provider_response_id != checkpoint.provider_response_id
            || proof.candidate.final_approval_id != Some(claim.approval_id().0)
        {
            return Err(AiError::Conflict);
        }
        let call =
            AiToolCallRecord::find_by_id(self.run_service.custody_database(), &source.candidate_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let approval = AiApprovalRecord::find_by_id(
            self.run_service.custody_database(),
            &claim.approval_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        validate_native_approval(lease, &proof.preparation, &call, &approval)?;
        if approval.state != "resume_claimed"
            || approval.consumed_uses != 0
            || approval.consumed_at.is_some()
            || approval.expires_at <= self.clock.now().unix_timestamp()
            || call.completed_at.is_some()
            || call.protected_result.is_some()
        {
            return Err(AiError::Conflict);
        }
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        if current.reference() != principal.reference() || current_policy != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        self.reauthorize_native_rules(lease, &source).await?;
        let response_id = proof
            .provider
            .provider_response_id
            .clone()
            .ok_or(AiError::Conflict)?;
        Ok(AiAdoptedSupervisedProviderTurn {
            checkpoint_id: parked_id,
            approval_id: claim.approval_id(),
            tool_call_id: claim.tool_call_id(),
            provider_turns: source.provider_turns,
            total_tool_calls: source.total_tool_calls,
            scope,
            correlation_id: source.correlation_id.clone(),
            result_egress_route: AiToolResultEgressRoute::from_checkpoint_value(
                source.result_egress_route.clone(),
            )?,
            provider_result: proof.provider,
            provider_result_value: source.provider_result.clone(),
            pending_continuation: crate::ModelContinuation::ProviderResponse { response_id },
            rule_fingerprint: source.rule_fingerprint.clone(),
            rule_usage: source.rule_usage,
            native: Some(Box::new(source)),
            native_source_checkpoint_id: Some(id),
        })
    }
}
