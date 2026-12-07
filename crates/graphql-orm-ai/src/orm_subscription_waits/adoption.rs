use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use uuid::Uuid;

use super::service::OrmAiSubscriptionWaitService;
use super::support::{
    ProtectedProviderResult, ProtectedWaitOutcome, ProtectedWaitRequest, map_source,
    run_step_row_version_only, tool_call_exact_state, valid_provider_snapshot,
};
use crate::orm_runs::{
    canonical_second, exact_state, load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::{content_context, map_orm, map_transaction, record_scope};
use crate::orm_tools::canonical_json_hash;
use crate::persistence::{
    AiRunCheckpointRecord, AiRunRecord, AiRunStepRecord, AiSessionRecord,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiToolCallRecord, UpdateAiRunRecordInput,
    UpdateAiRunStepRecordInput, UpdateAiSubscriptionWaitAdoptionRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{
    AiError, AiReplayableSubscriptionEvent, AiRunLease, AiToolCallId, AiToolId,
    AiToolResultEgressRoute, GraphqlInvocationContext, ToolGraphqlRequest,
};

impl OrmAiSubscriptionWaitService {
    pub(super) async fn adopt_wait(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let checkpoint = AiRunCheckpointRecord::find_by_id(self.custody_database(), &checkpoint_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind != "subscription_wait_adopted" {
            return Ok(None);
        }
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if lease.latest_checkpoint_id() != Some(checkpoint_id)
            || waiter.state != "adopted"
            || waiter.run_id != lease.run_id().0
            || waiter.session_id != lease.session_id().0
            || adoption.waiter_id != waiter.id
            || adoption.run_id != waiter.run_id
            || adoption.tool_call_id != waiter.tool_call_id
            || adoption.state != "queued"
            || adoption.claimed_attempt_id.is_some()
            || adoption.claimed_lease_generation.is_some()
            || adoption.consumed_at.is_some()
            || adoption.checkpoint_fingerprint != checkpoint.checkpoint_hash
            || checkpoint.run_id != waiter.run_id
            || checkpoint.attempt_id != waiter.source_attempt_id
            || checkpoint.lease_generation != waiter.source_lease_generation
            || checkpoint.protected_state.is_none()
            || adoption.protected_outcome.is_none()
        {
            return Err(AiError::Conflict);
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if &principal_reference != lease.principal_reference()
            || canonical_json_hash(&waiter.principal_reference)?
                != waiter.principal_reference_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let principal = self
            .runtime
            .resolve_current_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_session(&principal, &session, lease, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                waiter
                    .protected_request
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let request_payload: ProtectedWaitRequest =
            serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
        let outcome_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_wait_adoptions",
                    adoption.id,
                    "protected_outcome",
                    &scope,
                ),
                adoption
                    .protected_outcome
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        if canonical_json_hash(&outcome_value)? != adoption.outcome_fingerprint {
            return Err(AiError::Conflict);
        }
        let outcome: ProtectedWaitOutcome =
            serde_json::from_value(outcome_value).map_err(|_| AiError::PersistenceFailed)?;
        let provider: ProtectedProviderResult =
            serde_json::from_value(request_payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        let tool_id = AiToolId::parse(provider_tool.tool_id.clone())?;
        let provider_definition = self
            .runtime
            .tool_catalog()
            .subscription_capability_model_definition(
                &tool_id,
                provider_tool.provider_name.clone(),
            )?;
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &tool_id,
                &request_payload.capability_fingerprint,
                provider_tool.arguments.clone(),
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            _,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if outcome.format_version != 1
            || outcome.waiter_id.0 != waiter.id
            || outcome.outcome_kind != adoption.outcome_kind
            || outcome.source_event_fingerprint != adoption.source_event_fingerprint
            || outcome.egress_decision_id.0.is_nil()
            || outcome.provider_call_id != provider_tool.call_id
            || outcome.tool_id != provider_tool.tool_id
            || outcome.provider_turns != request_payload.provider_turns
            || outcome.total_tool_calls != request_payload.total_tool_calls
            || !valid_provider_snapshot(&provider, &outcome.pending_continuation)
            || provider_definition.provider_name != provider_tool.provider_name
            || provider_definition.fingerprint != provider_tool.tool_fingerprint
            || descriptor != request_payload.descriptor
            || disclosure_schema != request_payload.disclosure_schema
            || variables != request_payload.variables
            || condition != request_payload.condition
            || i64::from(maximum_events) != waiter.maximum_events
            || capability_fingerprint != waiter.capability_fingerprint
            || plan_fingerprint != waiter.plan_fingerprint
            || descriptor.fingerprint != waiter.compiled_descriptor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Conflict)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id: AiToolCallId(waiter.tool_call_id),
                scope: scope.clone(),
                correlation_id: request_payload.correlation_id,
                causation_id: provider.budget_reservation_id.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(&principal_reference, &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), &principal_reference)?;
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &request_payload.rule_fingerprint,
            request_payload.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let resolved = self.sources.resolve_compiled(&descriptor)?;
        if resolved.descriptor.source_id() != waiter.source_id
            || resolved.descriptor.fingerprint() != waiter.source_registration_fingerprint
        {
            return Err(AiError::Conflict);
        }
        if let Some(event_value) = outcome.source_event {
            let event = AiReplayableSubscriptionEvent::from_checkpoint_value(event_value)
                .map_err(map_source)?;
            let event_response = resolved
                .source
                .authorize_event(preauthorization.principal(), &request, &event)
                .await
                .map_err(map_source)?;
            let validated = self.runtime.validate_compiled_subscription_event(
                &descriptor,
                &disclosure_schema,
                event_response,
                &preauthorization,
            )?;
            let expected_event_fingerprint = canonical_json_hash(&json!({
                "eventId": event.event_id(),
                "positionFingerprint": event.position().fingerprint(),
                "output": validated.model_output(),
            }))?;
            if (outcome.outcome_kind == "matched" && validated.model_output() != outcome.output)
                || !matches!(outcome.outcome_kind.as_str(), "matched" | "event_limit")
                || outcome.source_event_fingerprint.as_deref()
                    != Some(expected_event_fingerprint.as_str())
            {
                return Err(AiError::Conflict);
            }
        } else if outcome.source_event_fingerprint.is_some() || outcome.outcome_kind == "matched" {
            return Err(AiError::Conflict);
        }
        let route =
            AiToolResultEgressRoute::from_checkpoint_value(request_payload.result_egress_route)?;
        if !route.matches_manifest(
            &outcome.egress_manifest,
            lease,
            &scope,
            provider.provider_kind.as_str(),
            &provider.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let decision = self
            .runtime
            .authorize_egress(&principal_reference, &outcome.egress_manifest)
            .await?;
        self.egress_audit
            .record(&outcome.egress_manifest, &decision)
            .await?;
        decision.authorize(&outcome.egress_manifest)?;
        let continuation = crate::AiAgentContinuation::from_subscription_result(
            outcome.pending_continuation,
            provider.reasoning_effort,
            outcome.provider_call_id,
            outcome.tool_id,
            outcome.output,
            outcome.egress_manifest,
            outcome.replay_tool_transfers,
        )?;
        self.claim_adoption(lease, &adoption).await?;
        Ok(Some(crate::AiAdoptedReadOnlyToolBatch::new(
            adoption.id,
            outcome.provider_turns,
            outcome.total_tool_calls,
            scope,
            continuation,
            request_payload.rule_fingerprint,
            request_payload.rule_usage,
        )))
    }

    async fn claim_adoption(
        &self,
        lease: &AiRunLease,
        adoption: &AiSubscriptionWaitAdoptionRecord,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        let adoption = adoption.clone();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        load_and_validate_active_lease(tx, &lease, now).await?;
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput {
                                    state: Some(StringFilter {
                                        eq: Some("queued".to_owned()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("claimed".to_owned()),
                                    claimed_attempt_id: Some(Some(lease.attempt_id())),
                                    claimed_lease_generation: Some(Some(lease.lease_generation())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(super) async fn consume_wait_adoption(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        let lease = lease.clone();
        let now = canonical_second(self.clock.now());
        let ttl = self.run_service.lease_ttl();
        let updated = retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        let adoption = tx
                            .find_by_id::<AiSubscriptionWaitAdoptionRecord>(&checkpoint_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&adoption.waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&adoption.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&adoption.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.latest_checkpoint_id != Some(checkpoint_id)
                            || adoption.state != "claimed"
                            || adoption.claimed_attempt_id != Some(lease.attempt_id())
                            || adoption.claimed_lease_generation != Some(lease.lease_generation())
                            || adoption.consumed_at.is_some()
                            || waiter.state != "adopted"
                            || call.state != "waiting_subscription"
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput::default(),
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("consumed".to_owned()),
                                    consumed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some("completed".to_owned()),
                                    authorization_code: Some(Some(
                                        "subscription_wait_adopted".to_owned()
                                    )),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some("completed".to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expires = now
                            .checked_add(ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        match tx
                            .compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    latest_checkpoint_id: Some(None),
                                    lease_expires_at: Some(Some(expires.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(run) => Ok(run),
                            _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        crate::orm_runs::lease_from_record(&updated).map_err(map_orm)
    }
}
