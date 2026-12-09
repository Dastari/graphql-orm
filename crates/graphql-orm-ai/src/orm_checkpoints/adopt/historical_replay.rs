//! Historical stateless replay turn, budget, tool, and egress verification.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::envelope::OpenedCheckpoint;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    canonical_json_hash, checkpoint_budget_matches, classification_value, valid_reference,
};
use crate::orm_support::map_orm;
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiRunStepRecord, AiToolCallRecord,
};
use crate::{AiError, AiRunLease, ContentProtectionContext};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_historical_replay<'a>(
        &self,
        lease: &AiRunLease,
        opened: &'a OpenedCheckpoint,
        durable_ids: &mut BTreeSet<Uuid>,
        provider_call_ids: &mut BTreeSet<&'a str>,
    ) -> Result<(), AiError> {
        let Some(evidence) = &opened.stateless_evidence else {
            return Ok(());
        };
        let mut historical_turn_budgets = BTreeMap::new();
        let mut unique_historical_budgets = BTreeSet::new();
        let historical_count = evidence
            .tools
            .len()
            .checked_sub(evidence.current_tool_count)
            .ok_or(AiError::Conflict)?;
        for (item, transfer) in evidence.tools[..historical_count]
            .iter()
            .zip(opened.continuation.replay_transfers())
        {
            if !opened.route.matches_manifest(
                transfer,
                lease,
                &opened.scope,
                &opened.provider_kind,
                &opened.provider_model,
            ) || transfer.sources.len() != 1
                || transfer.sources[0].kind != "application_tool_result"
            {
                return Err(AiError::EgressDenied);
            }
            let tool_id = crate::tool_media::source_call_hint(&transfer.sources[0].reference)
                .ok_or(AiError::Conflict)?;
            if !durable_ids.insert(tool_id) || !provider_call_ids.insert(item.call_id.as_str()) {
                return Err(AiError::Conflict);
            }
            let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if transfer.sources[0].reference
                != self
                    .expected_application_source(lease, &opened.scope, &call, &item.output)
                    .await?
            {
                return Err(AiError::EgressDenied);
            }
            let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool_id)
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
            let turn_budget_matches = match historical_turn_budgets.entry(item.provider_turn_index)
            {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    if historical_budget_id == opened.budget_reservation_id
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
                    opened.attempt_id,
                    opened.lease_generation,
                    &opened.scope,
                    &opened.principal_kind,
                    &opened.provider_kind,
                    &opened.provider_model,
                )
                || call.run_id != lease.run_id().0
                || call.lease_generation != opened.lease_generation
                || call.provider_call_id != item.call_id
                || call.provider_kind.as_deref() != Some(opened.provider_kind.as_str())
                || call.provider_model.as_deref() != Some(opened.provider_model.as_str())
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
                || step.lease_generation != opened.lease_generation
                || step.state != call.state
                || step.finished_at.is_none()
            {
                return Err(AiError::Conflict);
            }
            let arguments = self
                .open(
                    &opened.policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool_id.to_string(),
                        field: "protected_arguments".to_owned(),
                        scope: opened.scope.clone(),
                    },
                    call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            let result = self
                .open(
                    &opened.policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool_id.to_string(),
                        field: "protected_result".to_owned(),
                        scope: opened.scope.clone(),
                    },
                    call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            if arguments != item.arguments || result != item.output {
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
                || event.scope_kind != opened.scope.kind
                || event.scope_id != opened.scope.id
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
            != usize::try_from(opened.provider_turns.saturating_sub(1)).unwrap_or(usize::MAX)
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }
}
