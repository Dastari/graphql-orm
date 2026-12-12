//! Atomic persistence of one prepared wait registration.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    coordinator_checkpoint_hash, exact_state, load_and_validate_active_lease, retry_transaction,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_support::{map_transaction, record_scope};
use crate::persistence::{
    AiAuditEventRecord, AiRunAttemptOutcomeRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunStepRecord, AiSessionRecord,
    AiSubscriptionWaiterRecord, AiToolCallRecord, CreateAiAuditEventRecordInput,
    CreateAiRunAttemptOutcomeRecordInput, CreateAiRunCheckpointRecordInput,
    CreateAiRunStepRecordInput, CreateAiSubscriptionWaiterRecordInput, CreateAiToolCallRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunLease, AiRunState, AiScope, ai_scope_key};

#[derive(Clone)]
pub(super) struct PreparedWaitRegistration {
    pub(super) waiter_id: Uuid,
    pub(super) tool_call_id: Uuid,
    pub(super) source_id: String,
    pub(super) source_registration_fingerprint: String,
    pub(super) principal_reference: serde_json::Value,
    pub(super) principal_reference_fingerprint: String,
    pub(super) source_checkpoint_id: Uuid,
    pub(super) source_checkpoint_fingerprint: String,
    pub(super) parked_checkpoint_id: Uuid,
    pub(super) parked_checkpoint_fingerprint: String,
    pub(super) protected_parked_checkpoint: serde_json::Value,
    pub(super) scope: AiScope,
    pub(super) target_id: String,
    pub(super) semantic_catalog_fingerprint: String,
    pub(super) operation_fingerprint: String,
    pub(super) target_schema_fingerprint: String,
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    pub(super) compiled_descriptor_fingerprint: String,
    pub(super) operation_name: String,
    pub(super) operation_document_hash: String,
    pub(super) result_projection_fingerprint: String,
    pub(super) disclosure_schema_fingerprint: String,
    pub(super) variables_fingerprint: String,
    pub(super) condition_fingerprint: String,
    pub(super) waiter_fingerprint: String,
    pub(super) protected_request: serde_json::Value,
    pub(super) cursor_fingerprint: String,
    pub(super) protected_cursor: serde_json::Value,
    pub(super) maximum_events: i64,
    pub(super) expires_at: i64,
    pub(super) provider_call_key: String,
    pub(super) provider_call_id: String,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: Uuid,
    pub(super) tool_id: String,
    pub(super) tool_fingerprint: String,
    pub(super) provider_tool_id: Option<String>,
    pub(super) provider_tool_fingerprint: Option<String>,
    pub(super) protected_arguments: serde_json::Value,
    pub(super) argument_hash: String,
    pub(super) correlation_id: String,
    pub(super) causation_id: String,
    pub(super) authorization_policy_version: String,
    pub(super) authorization_state_digest: String,
    pub(super) provider_turn_index: i64,
    pub(super) tool_step_index: i64,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
}

impl OrmAiSubscriptionWaitService {
    pub(super) async fn persist_registration(
        &self,
        lease: &AiRunLease,
        registration: PreparedWaitRegistration,
        now: OffsetDateTime,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let registration = registration.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        if run.state != AiRunState::Running.as_str() {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind
                                != registration.expected_owner_principal_kind
                            || session.owner_subject != registration.expected_owner_subject
                            || record_scope(&session) != registration.scope
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let checkpoint_id = run
                            .latest_checkpoint_id
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let checkpoint = tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(checkpoint_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if checkpoint.id != registration.source_checkpoint_id
                            || checkpoint.checkpoint_hash
                                != registration.source_checkpoint_fingerprint
                            || checkpoint.run_id != run.id
                            || checkpoint.attempt_id != lease.attempt_id()
                            || checkpoint.lease_generation != lease.lease_generation()
                            || checkpoint.checkpoint_kind != "provider_turn_persisted"
                            || checkpoint.provider_response_id != registration.provider_response_id
                            || checkpoint.budget_reservation_id
                                != Some(registration.budget_reservation_id)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expected_parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
                            lease.run_id(),
                            lease.attempt_id(),
                            lease.lease_generation(),
                            registration.parked_checkpoint_id,
                            "subscription_wait_parked",
                            &registration.provider_kind,
                            &registration.provider_model,
                            registration.provider_response_id.as_deref(),
                            registration.budget_reservation_id,
                            &registration.protected_parked_checkpoint,
                        )
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if expected_parked_checkpoint_fingerprint
                            != registration.parked_checkpoint_fingerprint
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    state: Some(
                                        AiRunState::WaitingSubscription.as_str().to_owned()
                                    ),
                                    attempt_id: Some(None),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    next_attempt_at: Some(None),
                                    latest_checkpoint_id: Some(Some(
                                        registration.parked_checkpoint_id,
                                    )),
                                    error_code: Some(Some(
                                        "subscription_wait_registered".to_owned()
                                    )),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: registration.parked_checkpoint_id,
                            run_id: run.id,
                            attempt_id: lease.attempt_id(),
                            lease_generation: lease.lease_generation(),
                            checkpoint_kind: "subscription_wait_parked".to_owned(),
                            provider_response_id: registration.provider_response_id.clone(),
                            budget_reservation_id: Some(registration.budget_reservation_id),
                            assistant_message_id: None,
                            protected_state: Some(registration.protected_parked_checkpoint),
                            checkpoint_hash: registration.parked_checkpoint_fingerprint.clone(),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunStepRecord>(CreateAiRunStepRecordInput {
                            id: registration.tool_call_id,
                            run_id: run.id,
                            step_index: registration.tool_step_index,
                            step_kind: "subscription_wait".to_owned(),
                            state: "waiting_subscription".to_owned(),
                            lease_generation: lease.lease_generation(),
                            started_at: Some(now.unix_timestamp()),
                            finished_at: None,
                            error_code: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiToolCallRecord>(CreateAiToolCallRecordInput {
                            id: registration.tool_call_id,
                            run_id: run.id,
                            provider_call_key: registration.provider_call_key,
                            provider_call_id: registration.provider_call_id,
                            provider_kind: Some(registration.provider_kind),
                            provider_model: Some(registration.provider_model),
                            provider_response_id: registration.provider_response_id,
                            budget_reservation_id: Some(registration.budget_reservation_id),
                            provider_turn_index: registration.provider_turn_index,
                            tool_call_index: 0,
                            tool_id: registration.tool_id,
                            tool_fingerprint: registration.tool_fingerprint,
                            provider_tool_id: registration.provider_tool_id,
                            provider_tool_fingerprint: registration.provider_tool_fingerprint,
                            execution_provenance: None,
                            protected_arguments: Some(registration.protected_arguments),
                            argument_hash: registration.argument_hash,
                            protected_result: None,
                            protected_result_source: None,
                            payload_purged_at: None,
                            risk: "read_only".to_owned(),
                            authorization_code: Some("waiting_subscription".to_owned()),
                            authorization_policy_version: Some(
                                registration.authorization_policy_version,
                            ),
                            authorization_state_digest: Some(
                                registration.authorization_state_digest,
                            ),
                            disclosure_schema_fingerprint: Some(
                                registration.disclosure_schema_fingerprint.clone(),
                            ),
                            result_classification: None,
                            result_egress_decision_id: None,
                            result_egress_manifest_hash: None,
                            application_audit_ref: None,
                            approval_id: None,
                            idempotency_key: None,
                            correlation_id: Some(registration.correlation_id.clone()),
                            causation_id: Some(registration.causation_id),
                            delegation_reference: None,
                            lease_generation: lease.lease_generation(),
                            state: "waiting_subscription".to_owned(),
                            completed_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiSubscriptionWaiterRecord>(
                            CreateAiSubscriptionWaiterRecordInput {
                                id: registration.waiter_id,
                                run_id: run.id,
                                session_id: session.id,
                                tool_call_id: registration.tool_call_id,
                                source_attempt_id: lease.attempt_id(),
                                source_lease_generation: lease.lease_generation(),
                                source_checkpoint_id: registration.source_checkpoint_id,
                                source_checkpoint_fingerprint: registration
                                    .source_checkpoint_fingerprint,
                                parked_checkpoint_id: registration.parked_checkpoint_id,
                                parked_checkpoint_fingerprint: registration
                                    .parked_checkpoint_fingerprint,
                                owner_principal_kind: registration
                                    .expected_owner_principal_kind
                                    .clone(),
                                owner_subject: registration.expected_owner_subject.clone(),
                                principal_reference: registration.principal_reference,
                                principal_reference_fingerprint: registration
                                    .principal_reference_fingerprint,
                                scope_key: ai_scope_key(&registration.scope),
                                scope_kind: registration.scope.kind,
                                scope_id: registration.scope.id,
                                tenant_id: registration.scope.tenant_id,
                                target_id: registration.target_id,
                                source_id: registration.source_id,
                                source_registration_fingerprint: registration
                                    .source_registration_fingerprint,
                                semantic_catalog_fingerprint: registration
                                    .semantic_catalog_fingerprint,
                                operation_fingerprint: registration.operation_fingerprint,
                                target_schema_fingerprint: registration.target_schema_fingerprint,
                                capability_fingerprint: registration.capability_fingerprint,
                                plan_fingerprint: registration.plan_fingerprint,
                                compiled_descriptor_fingerprint: registration
                                    .compiled_descriptor_fingerprint,
                                operation_name: registration.operation_name,
                                operation_document_hash: registration.operation_document_hash,
                                result_projection_fingerprint: registration
                                    .result_projection_fingerprint,
                                disclosure_schema_fingerprint: registration
                                    .disclosure_schema_fingerprint,
                                variables_fingerprint: registration.variables_fingerprint,
                                condition_fingerprint: registration.condition_fingerprint,
                                waiter_fingerprint: registration.waiter_fingerprint,
                                protected_request: Some(registration.protected_request),
                                cursor_fingerprint: registration.cursor_fingerprint,
                                protected_cursor: Some(registration.protected_cursor),
                                events_examined: 0,
                                maximum_events: registration.maximum_events,
                                expires_at: registration.expires_at,
                                state: "waiting".to_owned(),
                                claim_owner: None,
                                claim_generation: 0,
                                claim_expires_at: None,
                                claim_failure_kinds: 0,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunAttemptOutcomeRecord>(
                            CreateAiRunAttemptOutcomeRecordInput {
                                attempt_id: lease.attempt_id(),
                                run_id: run.id,
                                lease_generation: lease.lease_generation(),
                                worker_id: lease.worker_id().to_owned(),
                                final_state: AiRunState::WaitingSubscription.as_str().to_owned(),
                                outcome_code: "subscription_wait_registered".to_owned(),
                                provider_response_id: checkpoint.provider_response_id,
                                finished_at: now.unix_timestamp(),
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: registration.expected_owner_principal_kind,
                            actor_subject: registration.expected_owner_subject,
                            action: "ai.subscription_wait.register".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: registration.waiter_id.to_string(),
                            outcome: "waiting".to_owned(),
                            reason_code: "replay_then_live_registered".to_owned(),
                            correlation_id: registration.correlation_id,
                            causation_id: Some(registration.tool_call_id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
