use std::collections::{BTreeMap, BTreeSet};

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use uuid::Uuid;

use super::service::OrmAiCoordinatorCheckpointService;
use super::validation::{
    canonical_json_hash, checkpoint_budget_matches, classification_value, valid_reference,
};
use crate::agent_loop::AiStatelessConversationEvidence;
use crate::orm_support::map_orm;
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiRunAttemptRecord, AiRunCheckpointRecord,
    AiRunStepRecord, AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiToolCallRecord,
};
use crate::provider_calls::{
    ReplayToolSource, replay_tool_source, valid_withheld_replay_output, withheld_replay_manifest,
};
use crate::{
    AiAgentContinuation, AiContentProtectionPolicy, AiEgressManifest, AiError, AiRunLease, AiScope,
    AiToolResultEgressRoute, ContentProtectionContext,
};

impl OrmAiCoordinatorCheckpointService {
    async fn verify_replay_attempt(
        &self,
        lease: &AiRunLease,
        attempt_id: Uuid,
        generation: i64,
    ) -> Result<(), AiError> {
        let claim =
            AiRunAttemptRecord::find_by_id(self.run_service.custody_database(), &attempt_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if claim.run_id != lease.run_id().0 || claim.lease_generation != generation {
            return Err(AiError::Conflict);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn validate_subscription_replay(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        waiter: &AiSubscriptionWaiterRecord,
        checkpoint_generation: i64,
        call_id: &str,
        tool_id: &str,
        output: &serde_json::Value,
        transfer: &AiEgressManifest,
        withheld_hash: Option<&str>,
    ) -> Result<i64, AiError> {
        let adoptions =
            AiSubscriptionWaitAdoptionRecord::query(self.run_service.custody_database().pool())
                .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                    waiter_id: Some(UuidFilter {
                        eq: Some(waiter.id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .limit(2)
                .fetch_all()
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?;
        let adoption = match adoptions.as_slice() {
            [adoption] => adoption,
            [] => return Err(AiError::NotFound),
            _ => return Err(AiError::Conflict),
        };
        let delivery_attempt = adoption.claimed_attempt_id.ok_or(AiError::Conflict)?;
        let delivery_generation = adoption.claimed_lease_generation.ok_or(AiError::Conflict)?;
        if adoption.run_id != waiter.run_id
            || adoption.tool_call_id != waiter.tool_call_id
            || adoption.state != "consumed"
            || adoption.consumed_at.is_none()
            || delivery_generation <= waiter.source_lease_generation
            || delivery_generation > checkpoint_generation
        {
            return Err(AiError::Conflict);
        }
        self.verify_replay_attempt(lease, delivery_attempt, delivery_generation)
            .await?;
        let value = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_subscription_wait_adoptions".to_owned(),
                    row_id: adoption.id.to_string(),
                    field: "protected_outcome".to_owned(),
                    scope: scope.clone(),
                },
                adoption
                    .protected_outcome
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        if canonical_json_hash(&value)? != adoption.outcome_fingerprint {
            return Err(AiError::Conflict);
        }
        let mut original: crate::orm_subscription_waits::ProtectedWaitOutcome =
            serde_json::from_value(value).map_err(|_| AiError::Conflict)?;
        if original.waiter_id.0 != waiter.id
            || original.provider_call_id != call_id
            || original.tool_id != tool_id
        {
            return Err(AiError::Conflict);
        }
        original.egress_manifest.estimated_bytes = original.egress_manifest.estimated_bytes.max(
            crate::provider::tool_result_egress_bytes(call_id, tool_id, &original.output),
        );
        let matches = if let Some(hash) = withheld_hash {
            let original_bytes = original.output.to_string().len();
            hash == original.egress_manifest.stable_hash()
                && output.to_string().len() <= original_bytes
                && withheld_replay_manifest(&original.egress_manifest, call_id, tool_id, output)
                    .as_ref()
                    == Some(transfer)
        } else {
            &original.output == output && &original.egress_manifest == transfer
        };
        if !matches {
            return Err(AiError::EgressDenied);
        }
        Ok(delivery_generation)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn verify_stateless_replay_evidence<'a>(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        principal_kind: &str,
        checkpoint: &AiRunCheckpointRecord,
        reservation: &AiBudgetReservationRecord,
        budget_reservation_id: Uuid,
        provider_turns: u32,
        route: &AiToolResultEgressRoute,
        continuation: &AiAgentContinuation,
        evidence: &'a AiStatelessConversationEvidence,
        durable_ids: &mut BTreeSet<Uuid>,
        provider_call_ids: &mut BTreeSet<&'a str>,
    ) -> Result<(), AiError> {
        let mut historical_turn_budgets = BTreeMap::new();
        let mut unique_historical_budgets = BTreeSet::new();
        let historical_count = evidence
            .tools
            .len()
            .checked_sub(evidence.current_tool_count)
            .ok_or(AiError::Conflict)?;
        let historical = evidence.tools[..historical_count]
            .iter()
            .zip(continuation.replay_transfers());
        let mut waits = continuation
            .replay_transfers()
            .iter()
            .filter_map(|transfer| match replay_tool_source(transfer) {
                Some((ReplayToolSource::Subscription(waiter_id), _)) => Some(waiter_id),
                _ => None,
            });
        let wait = if let Some(waiter_id) = waits.next() {
            if waits.next().is_some() {
                return Err(AiError::Conflict);
            }
            let waiter = AiSubscriptionWaiterRecord::find_by_id(
                self.run_service.custody_database(),
                &waiter_id,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
            if waiter.run_id != lease.run_id().0
                || waiter.session_id != lease.session_id().0
                || waiter.scope_kind != scope.kind
                || waiter.scope_id != scope.id
                || waiter.tenant_id != scope.tenant_id
                || waiter.owner_subject != lease.principal_reference().subject
                || waiter.owner_principal_kind != principal_kind
                || waiter.state != "adopted"
                || waiter.source_lease_generation >= checkpoint.lease_generation
            {
                return Err(AiError::Conflict);
            }
            Some(waiter)
        } else {
            None
        };
        let mut minimum_generation = 1;
        for (item, transfer) in historical {
            if !route.matches_manifest(
                transfer,
                lease,
                scope,
                &reservation.provider_kind,
                &reservation.provider_model,
            ) {
                return Err(AiError::EgressDenied);
            }
            let (source, withheld_hash) =
                replay_tool_source(transfer).ok_or(AiError::EgressDenied)?;
            if withheld_hash.is_some()
                && !valid_withheld_replay_output(
                    transfer,
                    &item.call_id,
                    &item.tool_id,
                    &item.output,
                )
            {
                return Err(AiError::EgressDenied);
            }
            let database = self.run_service.custody_database();
            let (tool_id, waiter) = match source {
                ReplayToolSource::Application(id) => (id, None),
                ReplayToolSource::Subscription(id) => {
                    let waiter = wait
                        .as_ref()
                        .filter(|waiter| waiter.id == id)
                        .ok_or(AiError::Conflict)?;
                    (waiter.tool_call_id, Some(waiter))
                }
            };
            if !durable_ids.insert(tool_id) || !provider_call_ids.insert(item.call_id.as_str()) {
                return Err(AiError::Conflict);
            }
            let call = AiToolCallRecord::find_by_id(database, &tool_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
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
            // The committed budget identifies the originating attempt in
            // every supported checkpoint format. A recovered checkpoint
            // can carry turns produced by several earlier claims.
            let historical_attempt = historical_budget.attempt_id;
            let historical_generation = historical_budget.lease_generation;
            if historical_generation < minimum_generation
                || historical_generation > checkpoint.lease_generation
                || (historical_generation == checkpoint.lease_generation
                    && historical_attempt != checkpoint.attempt_id)
                || waiter.is_some_and(|waiter| {
                    historical_attempt != waiter.source_attempt_id
                        || historical_generation != waiter.source_lease_generation
                })
            {
                return Err(AiError::Conflict);
            }
            minimum_generation = historical_generation;
            let turn_budget_matches = match historical_turn_budgets.entry(item.provider_turn_index)
            {
                std::collections::btree_map::Entry::Vacant(entry) => {
                    if historical_budget_id == budget_reservation_id
                        || !unique_historical_budgets.insert(historical_budget_id)
                    {
                        false
                    } else {
                        self.verify_replay_attempt(
                            lease,
                            historical_attempt,
                            historical_generation,
                        )
                        .await?;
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
                    historical_attempt,
                    historical_generation,
                    scope,
                    principal_kind,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                )
                || call.run_id != lease.run_id().0
                || call.lease_generation != historical_generation
                || call.provider_call_id != item.call_id
                || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
                || call.provider_response_id.is_some()
                || call.provider_turn_index != item.provider_turn_index
                || usize::try_from(call.tool_call_index).ok() != Some(item.tool_call_index)
                || !crate::orm_tools::row_records_parts(
                    &call,
                    &item.call_id,
                    &item.tool_id,
                    &item.tool_fingerprint,
                    &item.arguments,
                )?
                || call.risk != "read_only"
                || call.approval_id.is_some()
                || !matches!(call.state.as_str(), "completed" | "execution_failed")
                || call.authorization_code.is_none()
                || call.disclosure_schema_fingerprint.is_none()
                || (call.state == "completed"
                    && (call.authorization_policy_version.is_none()
                        || call.authorization_state_digest.is_none()))
                || call.completed_at.is_none()
                || call
                    .correlation_id
                    .as_deref()
                    .is_none_or(|value| !valid_reference(value))
                || step.run_id != lease.run_id().0
                || step.lease_generation != historical_generation
                || step.state != call.state
                || step.finished_at.is_none()
            {
                return Err(AiError::Conflict);
            }
            let arguments = self
                .open(
                    policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool_id.to_string(),
                        field: "protected_arguments".to_owned(),
                        scope: scope.clone(),
                    },
                    call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            if !crate::orm_tools::protected_arguments_match(
                &call,
                &item.tool_fingerprint,
                &item.arguments,
                &arguments,
            )? {
                return Err(AiError::Conflict);
            }
            if let Some(waiter) = waiter {
                if call.state != "completed"
                    || call.authorization_code.as_deref() != Some("subscription_wait_adopted")
                    || call.tool_fingerprint != waiter.capability_fingerprint
                {
                    return Err(AiError::Conflict);
                }
                minimum_generation = self
                    .validate_subscription_replay(
                        lease,
                        scope,
                        policy,
                        waiter,
                        checkpoint.lease_generation,
                        &item.call_id,
                        &item.tool_id,
                        &item.output,
                        transfer,
                        withheld_hash,
                    )
                    .await?;
                continue;
            }
            if call.provider_tool_id.is_some() {
                return Err(AiError::Conflict);
            }
            let original_manifest_hash = transfer.stable_hash();
            let manifest_hash = withheld_hash.unwrap_or(&original_manifest_hash);
            let classification = call
                .result_classification
                .as_deref()
                .ok_or(AiError::Conflict)?;
            if call.result_egress_manifest_hash.as_deref() != Some(manifest_hash) {
                return Err(AiError::Conflict);
            }
            if withheld_hash.is_none() {
                if classification != classification_value(transfer.maximum_classification())
                    || transfer.sources[0].reference
                        != self
                            .expected_application_source(lease, scope, &call, &item.output)
                            .await?
                {
                    return Err(AiError::EgressDenied);
                }
                let result = self
                    .open(
                        policy,
                        ContentProtectionContext {
                            entity: "graphql_orm_ai_tool_calls".to_owned(),
                            row_id: tool_id.to_string(),
                            field: "protected_result".to_owned(),
                            scope: scope.clone(),
                        },
                        call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                    )
                    .await?;
                if result != item.output {
                    return Err(AiError::Conflict);
                }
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
                || (withheld_hash.is_none()
                    && (u64::try_from(event.estimated_bytes).ok()
                        != Some(transfer.estimated_bytes)
                        || u64::try_from(event.estimated_tokens).ok()
                            != Some(transfer.estimated_tokens)))
            {
                return Err(AiError::EgressDenied);
            }
        }
        if historical_turn_budgets.len()
            != usize::try_from(provider_turns.saturating_sub(1)).unwrap_or(usize::MAX)
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }
}
