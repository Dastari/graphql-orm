//! Checkpoint envelope opening, hash verification, and payload validation for
//! persisted supervised provider turns.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_checkpoints::payloads::{CoordinatorCheckpointPayload, ProviderResultSnapshot};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    checkpoint_budget_matches, enforce_size, principal_reference_kind, valid_reference,
};
use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_support::map_orm;
use crate::persistence::{AiBudgetReservationRecord, AiRunCheckpointRecord};
use crate::{
    AiContentProtectionPolicy, AiError, AiRuleRunUsage, AiRunLease, AiScope,
    AiToolResultEgressRoute, ContentProtectionContext,
};

pub(super) struct OpenedSupervisedTurn {
    pub(super) provider_response_id: String,
    pub(super) budget_reservation_id: Uuid,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: AiToolResultEgressRoute,
    pub(super) provider_result: ProviderResultSnapshot,
    pub(super) provider_result_value: serde_json::Value,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn open_supervised_turn_checkpoint(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        checkpoint_id: Uuid,
        checkpoint: &AiRunCheckpointRecord,
    ) -> Result<OpenedSupervisedTurn, AiError> {
        let provider_response_id = checkpoint
            .provider_response_id
            .as_deref()
            .filter(|value| valid_reference(value))
            .ok_or(AiError::Conflict)?;
        let budget_reservation_id = checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?;
        let protected_state = checkpoint
            .protected_state
            .as_ref()
            .ok_or(AiError::Conflict)?;
        if checkpoint.run_id != lease.run_id().0
            || checkpoint.attempt_id != lease.attempt_id()
            || checkpoint.lease_generation != lease.lease_generation()
            || checkpoint.checkpoint_kind != "provider_turn_persisted"
            || checkpoint.assistant_message_id.is_some()
        {
            return Err(AiError::Conflict);
        }
        enforce_size(protected_state, self.limits.maximum_state_bytes)?;
        let reservation = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if !checkpoint_budget_matches(
            &reservation,
            lease,
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            scope,
            &principal_reference_kind(lease.principal_reference()),
            &reservation.provider_kind,
            &reservation.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let expected_hash = coordinator_checkpoint_hash(
            crate::AiRunId(checkpoint.run_id),
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            checkpoint.id,
            &checkpoint.checkpoint_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
            Some(provider_response_id),
            budget_reservation_id,
            protected_state,
        )?;
        if checkpoint.checkpoint_hash != expected_hash {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                protected_state,
            )
            .await?;
        enforce_size(&opened, self.limits.maximum_state_bytes)?;
        let provider_result_value = opened
            .get("providerResult")
            .cloned()
            .ok_or(AiError::Conflict)?;
        let payload: CoordinatorCheckpointPayload =
            serde_json::from_value(opened).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 2
            || payload.checkpoint_kind != "provider_turn_persisted"
            || payload.scope != *scope
            || payload.rule_fingerprint.len() != 64
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || !payload.completed_tools.is_empty()
            || payload.continuation.is_some()
            || !valid_reference(&payload.correlation_id)
            || payload.rule_usage.provider_calls() != u64::from(payload.provider_turns)
            || payload.rule_usage.steps()
                != u64::from(
                    payload
                        .total_tool_calls
                        .checked_sub(1)
                        .ok_or(AiError::Conflict)?,
                )
                .saturating_add(u64::from(payload.provider_turns))
        {
            return Err(AiError::Conflict);
        }
        let provider = payload.provider_result;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        if !(1..=2).contains(&provider.format_version)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.attempt_id != lease.attempt_id()
            || provider.lease_generation != lease.lease_generation()
            || provider.provider_kind.as_str() != reservation.provider_kind
            || provider.provider_model != reservation.provider_model
            || provider.reasoning_effort.as_str() != reservation.reasoning_effort
            || provider.provider_response_id.as_deref() != Some(provider_response_id)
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
        Ok(OpenedSupervisedTurn {
            provider_response_id: provider_response_id.to_owned(),
            budget_reservation_id,
            provider_kind: reservation.provider_kind,
            provider_model: reservation.provider_model,
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            correlation_id: payload.correlation_id,
            result_egress_route: route,
            provider_result: provider,
            provider_result_value,
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
        })
    }
}
