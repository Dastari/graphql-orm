//! Read-only, automatic-mutation, and classified-mutation checkpoint adoption.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::native;
use super::payloads::{CompletedToolCheckpointClass, CoordinatorCheckpointPayload};
use super::service::OrmAiCoordinatorCheckpointService;
use super::support::{
    canonical_json_hash, checkpoint_budget_matches, classification_value, enforce_size,
    principal_reference_kind, valid_reference, validate_session_binding,
};
use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_support::map_orm;
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiRunCheckpointRecord, AiRunStepRecord,
    AiSessionRecord, AiToolCallRecord,
};
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedClassifiedMutationBatch, AiAdoptedReadOnlyToolBatch,
    AiAgentCheckpointAdopter, AiAgentContinuation, AiError, AiRunLease, AiScope,
    AiToolResultEgressRoute, ContentProtectionContext, ModelInputBlock,
};

impl OrmAiCoordinatorCheckpointService {
    /// Reopens one exact completed automatic-mutation result under current
    /// authority without replaying its non-idempotent resolver.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the latest checkpoint is the exact
    /// automatic-mutation kind and every provider, tool, result, egress,
    /// principal, rule, and lease binding remains valid.
    pub async fn adopt_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self
                .adopt(
                    lease,
                    checkpoint_id,
                    CompletedToolCheckpointClass::AutomaticMutation,
                )
                .await
                .map(AiAdoptedAutomaticMutationBatch::new)
                .map(Some),
            None => Ok(None),
        }
    }

    /// Selects the exact durable classified-mutation checkpoint kind and then
    /// applies that kind's closed validation contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for missing, unknown, mismatched, malformed, or
    /// unauthorized checkpoint state. A failed proof is never retried as a
    /// different checkpoint class.
    pub async fn adopt_classified_mutation_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.run_id != lease.run_id().0 {
            return Err(AiError::Conflict);
        }
        match checkpoint.checkpoint_kind.as_str() {
            // Terminal native effects are evidence only, never executable continuation work.
            crate::orm_runs::native_checkpoints::COMPLETED_KIND => Err(AiError::Conflict),
            "supervised_tool_batch_persisted" | native::OUTCOME_KIND => self
                .adopt_supervised_tool_batch(lease)
                .await
                .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Supervised)),
            "automatic_mutation_batch_persisted" => self
                .adopt_automatic_mutation_batch(lease)
                .await
                .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Automatic)),
            _ => Err(AiError::Conflict),
        }
    }

    /// Atomically consumes an adopted automatic-mutation checkpoint before
    /// any provider continuation.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the exact checkpoint remains current under
    /// the running lease's row-version fence.
    pub async fn consume_automatic_mutation_before_provider(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(
                lease,
                adopted.checkpoint_id(),
                CompletedToolCheckpointClass::AutomaticMutation.checkpoint_kind(),
            )
            .await
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
        class: CompletedToolCheckpointClass,
    ) -> Result<AiAdoptedReadOnlyToolBatch, AiError> {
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
        let expected_turn_index = i64::from(
            payload
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        let mut durable_ids = BTreeSet::new();
        let mut provider_call_ids = BTreeSet::new();
        let mut historical_turn_budgets = BTreeMap::new();
        let mut unique_historical_budgets = BTreeSet::new();
        let current_stateless_evidence = stateless_evidence
            .as_ref()
            .map(|evidence| &evidence.tools[evidence.tools.len() - evidence.current_tool_count..]);
        for (index, (((tool, provider_tool), input), transfer)) in payload
            .completed_tools
            .iter()
            .zip(&provider.tool_calls)
            .zip(continuation.input())
            .zip(continuation.transfers())
            .enumerate()
        {
            if !durable_ids.insert(tool.id)
                || !provider_call_ids.insert(tool.provider_call_id.as_str())
                || tool.provider_call_id != provider_tool.call_id
                || tool.model_input != *input
                || tool.egress_manifest != *transfer
            {
                return Err(AiError::Conflict);
            }
            let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = input
            else {
                return Err(AiError::Conflict);
            };
            if current_stateless_evidence.is_some_and(|evidence| {
                evidence.get(index).is_none_or(|item| {
                    item.call_id != provider_tool.call_id
                        || item.tool_id != provider_tool.tool_id
                        || provider_tool.provider_name.as_deref()
                            != Some(item.provider_name.as_str())
                        || item.tool_fingerprint != provider_tool.tool_fingerprint
                        || item.arguments != provider_tool.arguments
                        || item.output != *output
                })
            }) || call_id != &provider_tool.call_id
                || tool_id != &provider_tool.tool_id
                || !route.matches_manifest(
                    transfer,
                    lease,
                    &scope,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                )
                || transfer.sources.len() != 1
                || transfer.sources[0].kind != "application_tool_result"
                || crate::tool_media::source_call_hint(&transfer.sources[0].reference)
                    != Some(tool.id)
            {
                return Err(AiError::EgressDenied);
            }
            let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if transfer.sources[0].reference
                != self
                    .expected_application_source(lease, &scope, &call, output)
                    .await?
            {
                return Err(AiError::EgressDenied);
            }
            let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            let manifest_hash = transfer.stable_hash();
            let classification = classification_value(transfer.maximum_classification());
            if call.run_id != lease.run_id().0
                || call.lease_generation != checkpoint.lease_generation
                || call.provider_call_id != provider_tool.call_id
                || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
                || call.provider_response_id.as_deref() != provider_response_id
                || call.budget_reservation_id != Some(budget_reservation_id)
                || call.provider_turn_index != expected_turn_index
                || usize::try_from(call.tool_call_index).ok() != Some(index)
                || call.tool_id != provider_tool.tool_id
                || call.tool_fingerprint != provider_tool.tool_fingerprint
                || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
                || call.risk != class.durable_risk()
                || call.approval_id.is_some()
                || call.state != tool.state
                || !matches!(call.state.as_str(), "completed" | "execution_failed")
                || call.result_egress_manifest_hash.as_deref() != Some(manifest_hash.as_str())
                || call.result_egress_decision_id.is_none()
                || call.authorization_code.is_none()
                || call.disclosure_schema_fingerprint.is_none()
                || call.result_classification.as_deref() != Some(classification)
                || (call.state == "completed"
                    && (call.authorization_policy_version.is_none()
                        || call.authorization_state_digest.is_none()))
                || call.completed_at.is_none()
                || call.correlation_id.as_deref() != Some(payload.correlation_id.as_str())
                || step.run_id != lease.run_id().0
                || step.lease_generation != checkpoint.lease_generation
                || step.state != call.state
                || step.finished_at.is_none()
            {
                return Err(AiError::Conflict);
            }
            let arguments = self
                .open(
                    &policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool.id.to_string(),
                        field: "protected_arguments".to_owned(),
                        scope: scope.clone(),
                    },
                    call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            let result = self
                .open(
                    &policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool.id.to_string(),
                        field: "protected_result".to_owned(),
                        scope: scope.clone(),
                    },
                    call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            if arguments != provider_tool.arguments || result != *output {
                return Err(AiError::Conflict);
            }
            let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
            let event =
                AiEgressEventRecord::find_by_id(self.run_service.custody_database(), &decision_id)
                    .await
                    .map_err(|error| map_orm(OrmPublicError::from(error)))?
                    .ok_or(AiError::NotFound)?;
            if event.run_id != Some(lease.run_id().0)
                || event.principal_subject != lease.principal_reference().subject
                || event.scope_kind != scope.kind
                || event.scope_id != scope.id
                || event.manifest_hash != manifest_hash
                || event.destination != transfer.destination
                || event.capability != "tool_result"
                || event.classification != classification
                || event.outcome != "allow"
                || u64::try_from(event.estimated_bytes).ok() != Some(transfer.estimated_bytes)
                || u64::try_from(event.estimated_tokens).ok() != Some(transfer.estimated_tokens)
            {
                return Err(AiError::EgressDenied);
            }
        }
        if let Some(evidence) = &stateless_evidence {
            let historical_count = evidence
                .tools
                .len()
                .checked_sub(evidence.current_tool_count)
                .ok_or(AiError::Conflict)?;
            for (item, transfer) in evidence.tools[..historical_count]
                .iter()
                .zip(continuation.replay_transfers())
            {
                if !route.matches_manifest(
                    transfer,
                    lease,
                    &scope,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                ) || transfer.sources.len() != 1
                    || transfer.sources[0].kind != "application_tool_result"
                {
                    return Err(AiError::EgressDenied);
                }
                let tool_id = crate::tool_media::source_call_hint(&transfer.sources[0].reference)
                    .ok_or(AiError::Conflict)?;
                if !durable_ids.insert(tool_id) || !provider_call_ids.insert(item.call_id.as_str())
                {
                    return Err(AiError::Conflict);
                }
                let call =
                    AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool_id)
                        .await
                        .map_err(|error| map_orm(OrmPublicError::from(error)))?
                        .ok_or(AiError::NotFound)?;
                if transfer.sources[0].reference
                    != self
                        .expected_application_source(lease, &scope, &call, &item.output)
                        .await?
                {
                    return Err(AiError::EgressDenied);
                }
                let step =
                    AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool_id)
                        .await
                        .map_err(|error| map_orm(OrmPublicError::from(error)))?
                        .ok_or(AiError::NotFound)?;
                let historical_budget_id = call.budget_reservation_id.ok_or(AiError::Conflict)?;
                let historical_budget = AiBudgetReservationRecord::find_by_id(
                    self.run_service.custody_database(),
                    &historical_budget_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                let manifest_hash = transfer.stable_hash();
                let classification = classification_value(transfer.maximum_classification());
                let turn_budget_matches =
                    match historical_turn_budgets.entry(item.provider_turn_index) {
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            if historical_budget_id == budget_reservation_id
                                || !unique_historical_budgets.insert(historical_budget_id)
                            {
                                false
                            } else {
                                entry.insert(historical_budget_id);
                                true
                            }
                        }
                        std::collections::btree_map::Entry::Occupied(entry) => {
                            *entry.get() == historical_budget_id
                        }
                    };
                if !turn_budget_matches
                    || !checkpoint_budget_matches(
                        &historical_budget,
                        lease,
                        checkpoint.attempt_id,
                        checkpoint.lease_generation,
                        &scope,
                        &principal_kind,
                        &reservation.provider_kind,
                        &reservation.provider_model,
                    )
                    || call.run_id != lease.run_id().0
                    || call.lease_generation != checkpoint.lease_generation
                    || call.provider_call_id != item.call_id
                    || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                    || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
                    || call.provider_response_id.is_some()
                    || call.provider_turn_index != item.provider_turn_index
                    || usize::try_from(call.tool_call_index).ok() != Some(item.tool_call_index)
                    || call.tool_id != item.tool_id
                    || call.tool_fingerprint != item.tool_fingerprint
                    || call.argument_hash != canonical_json_hash(&item.arguments)?
                    || call.risk != "read_only"
                    || call.approval_id.is_some()
                    || !matches!(call.state.as_str(), "completed" | "execution_failed")
                    || call.result_egress_manifest_hash.as_deref() != Some(manifest_hash.as_str())
                    || call.result_egress_decision_id.is_none()
                    || call.authorization_code.is_none()
                    || call.disclosure_schema_fingerprint.is_none()
                    || call.result_classification.as_deref() != Some(classification)
                    || (call.state == "completed"
                        && (call.authorization_policy_version.is_none()
                            || call.authorization_state_digest.is_none()))
                    || call.completed_at.is_none()
                    || call
                        .correlation_id
                        .as_deref()
                        .is_none_or(|value| !valid_reference(value))
                    || step.run_id != lease.run_id().0
                    || step.lease_generation != checkpoint.lease_generation
                    || step.state != call.state
                    || step.finished_at.is_none()
                {
                    return Err(AiError::Conflict);
                }
                let arguments = self
                    .open(
                        &policy,
                        ContentProtectionContext {
                            entity: "graphql_orm_ai_tool_calls".to_owned(),
                            row_id: tool_id.to_string(),
                            field: "protected_arguments".to_owned(),
                            scope: scope.clone(),
                        },
                        call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                    )
                    .await?;
                let result = self
                    .open(
                        &policy,
                        ContentProtectionContext {
                            entity: "graphql_orm_ai_tool_calls".to_owned(),
                            row_id: tool_id.to_string(),
                            field: "protected_result".to_owned(),
                            scope: scope.clone(),
                        },
                        call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                    )
                    .await?;
                if arguments != item.arguments || result != item.output {
                    return Err(AiError::Conflict);
                }
                let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
                let event = AiEgressEventRecord::find_by_id(
                    self.run_service.custody_database(),
                    &decision_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                if event.run_id != Some(lease.run_id().0)
                    || event.principal_subject != lease.principal_reference().subject
                    || event.scope_kind != scope.kind
                    || event.scope_id != scope.id
                    || event.manifest_hash != manifest_hash
                    || event.destination != transfer.destination
                    || event.capability != "tool_result"
                    || event.classification != classification
                    || event.outcome != "allow"
                    || u64::try_from(event.estimated_bytes).ok() != Some(transfer.estimated_bytes)
                    || u64::try_from(event.estimated_tokens).ok() != Some(transfer.estimated_tokens)
                {
                    return Err(AiError::EgressDenied);
                }
            }
            if historical_turn_budgets.len()
                != usize::try_from(payload.provider_turns.saturating_sub(1)).unwrap_or(usize::MAX)
            {
                return Err(AiError::Conflict);
            }
        }
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        let current_rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || current_rules.rules().fingerprint() != payload.rule_fingerprint
            || payload.rule_usage.validate(&current_rules).is_err()
            || provider.tool_calls.iter().any(|tool| {
                let (maturity, approval) = class.rule_binding();
                current_rules
                    .rules()
                    .constrain_tool(&tool.tool_fingerprint, maturity, approval)
                    != Some(approval)
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        self.run_service
            .verify_adoption_fence(lease, checkpoint_id)
            .await?;
        Ok(AiAdoptedReadOnlyToolBatch::new(
            checkpoint_id,
            payload.provider_turns,
            payload.total_tool_calls,
            scope,
            continuation,
            payload.rule_fingerprint,
            payload.rule_usage,
        ))
    }
}

#[async_trait]
impl AiAgentCheckpointAdopter for OrmAiCoordinatorCheckpointService {
    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self
                .adopt(lease, checkpoint_id, CompletedToolCheckpointClass::ReadOnly)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(lease, checkpoint_id, "tool_batch_persisted")
            .await
    }
}
