//! Checkpoint envelope opening, hash verification, and payload validation.

use agql_auth::ResolvedPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_checkpoints::payloads::{
    CompletedToolCheckpointClass, CoordinatorCheckpointPayload, ProviderToolSnapshot,
    ToolResultSnapshot,
};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    checkpoint_budget_matches, enforce_size, principal_reference_kind, valid_reference,
    validate_session_binding,
};
use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_support::map_orm;
use crate::persistence::{AiBudgetReservationRecord, AiRunCheckpointRecord, AiSessionRecord};
use crate::{
    AiAgentContinuation, AiContentProtectionPolicy, AiError, AiRuleRunUsage, AiRunLease, AiScope,
    AiToolResultEgressRoute, ContentProtectionContext,
};

pub(super) struct StatelessToolEvidence {
    pub(super) provider_turn_index: i64,
    pub(super) tool_call_index: usize,
    pub(super) call_id: String,
    pub(super) tool_id: String,
    pub(super) provider_name: String,
    pub(super) tool_fingerprint: String,
    pub(super) arguments: serde_json::Value,
    pub(super) output: serde_json::Value,
}

pub(super) struct StatelessEvidence {
    pub(super) current_tool_count: usize,
    pub(super) tools: Vec<StatelessToolEvidence>,
}

pub(super) struct OpenedCheckpoint {
    pub(super) scope: AiScope,
    pub(super) principal: ResolvedPrincipal,
    pub(super) policy: AiContentProtectionPolicy,
    pub(super) principal_kind: String,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: Uuid,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) correlation_id: String,
    pub(super) provider_tool_calls: Vec<ProviderToolSnapshot>,
    pub(super) completed_tools: Vec<ToolResultSnapshot>,
    pub(super) route: AiToolResultEgressRoute,
    pub(super) continuation: AiAgentContinuation,
    pub(super) stateless_evidence: Option<StatelessEvidence>,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn open_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
        class: CompletedToolCheckpointClass,
    ) -> Result<OpenedCheckpoint, AiError> {
        if lease.state() != crate::AiRunState::Running {
            return Err(AiError::Conflict);
        }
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
        let principal_kind = principal_reference_kind(lease.principal_reference());
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let provider_response_id = checkpoint.provider_response_id.as_deref();
        if provider_response_id.is_some_and(|value| !valid_reference(value)) {
            return Err(AiError::Conflict);
        }
        let budget_reservation_id = checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?;
        let protected_state = checkpoint
            .protected_state
            .as_ref()
            .ok_or(AiError::Conflict)?;
        if checkpoint.run_id != lease.run_id().0
            || checkpoint.checkpoint_kind != class.checkpoint_kind()
            || checkpoint.assistant_message_id.is_some()
            || checkpoint.lease_generation <= 0
            || checkpoint.lease_generation > lease.lease_generation()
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
            &scope,
            &principal_kind,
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
            provider_response_id,
            budget_reservation_id,
            protected_state,
        )?;
        if checkpoint.checkpoint_hash != expected_hash {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                &policy,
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
        let payload: CoordinatorCheckpointPayload =
            serde_json::from_value(opened).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 2
            || payload.checkpoint_kind != class.checkpoint_kind()
            || payload.scope != scope
            || payload.rule_fingerprint.len() != 64
            || payload.rule_usage.provider_calls() != u64::from(payload.provider_turns)
            || payload.rule_usage.steps()
                != u64::from(payload.provider_turns)
                    .saturating_add(u64::from(payload.total_tool_calls))
            || !valid_reference(&payload.correlation_id)
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || payload.completed_tools.is_empty()
            || payload.completed_tools.len() > 4_096
            || payload.completed_tools.len() != payload.provider_result.tool_calls.len()
        {
            return Err(AiError::Conflict);
        }
        let provider = &payload.provider_result;
        if !(1..=2).contains(&provider.format_version)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.attempt_id != checkpoint.attempt_id
            || provider.lease_generation != checkpoint.lease_generation
            || provider.provider_kind.as_str() != reservation.provider_kind
            || provider.provider_model != reservation.provider_model
            || provider.reasoning_effort.as_str() != reservation.reasoning_effort
            || provider.provider_response_id.as_deref() != provider_response_id
            || provider.budget_reservation_id != budget_reservation_id
            || provider.tool_calls.is_empty()
            || provider
                .previous_response_id
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        let continuation = AiAgentContinuation::from_checkpoint_value(
            payload.continuation.ok_or(AiError::Conflict)?,
        )?;
        let stateless_evidence = continuation.stateless_evidence()?;
        if continuation.provider_response_id() != provider_response_id
            || continuation.input().len() != payload.completed_tools.len()
            || continuation.transfers().len() != payload.completed_tools.len()
        {
            return Err(AiError::Conflict);
        }
        match (&stateless_evidence, provider_response_id) {
            (None, Some(_)) => {}
            (Some(evidence), None)
                if matches!(class, CompletedToolCheckpointClass::ReadOnly)
                    && provider.previous_response_id.is_none()
                    && evidence.provider_turns == payload.provider_turns
                    && u32::try_from(evidence.tools.len()).ok()
                        == Some(payload.total_tool_calls)
                    && evidence.current_tool_count == payload.completed_tools.len()
                    && evidence.tools.len()
                        == continuation
                            .replay_transfers()
                            .len()
                            .saturating_add(continuation.transfers().len()) => {}
            _ => return Err(AiError::Conflict),
        }
        let stateless_evidence = stateless_evidence.map(|evidence| StatelessEvidence {
            current_tool_count: evidence.current_tool_count,
            tools: evidence
                .tools
                .into_iter()
                .map(|item| StatelessToolEvidence {
                    provider_turn_index: item.provider_turn_index,
                    tool_call_index: item.tool_call_index,
                    call_id: item.call_id,
                    tool_id: item.tool_id,
                    provider_name: item.provider_name,
                    tool_fingerprint: item.tool_fingerprint,
                    arguments: item.arguments,
                    output: item.output,
                })
                .collect(),
        });
        Ok(OpenedCheckpoint {
            scope,
            principal,
            policy,
            principal_kind,
            attempt_id: checkpoint.attempt_id,
            lease_generation: checkpoint.lease_generation,
            provider_response_id: checkpoint.provider_response_id,
            budget_reservation_id,
            provider_kind: reservation.provider_kind,
            provider_model: reservation.provider_model,
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
            correlation_id: payload.correlation_id,
            provider_tool_calls: payload.provider_result.tool_calls,
            completed_tools: payload.completed_tools,
            route,
            continuation,
            stateless_evidence,
        })
    }
}
