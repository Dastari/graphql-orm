use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    canonical_second, exact_state, lease_from_record, load_and_validate_active_lease,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiEgressEventRecord,
    AiEgressEventRecordWhereInput, AiProviderBackgroundSubmissionRecord, AiRunRecord,
    AiSessionRecord, CreateAiAuditEventRecordInput,
    CreateAiProviderBackgroundSubmissionRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunLease, AiRunState};

use super::super::types::BackgroundSubmissionState;
use super::service::OrmAiOpenAiBackgroundSubmissionService;
use super::validation::PreparedBackgroundSubmission;

impl OrmAiOpenAiBackgroundSubmissionService {
    pub(super) async fn prepare(
        &self,
        lease: &AiRunLease,
        prepared: &PreparedBackgroundSubmission,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let expiry = now
            .checked_add(self.run_service.lease_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        let lease = lease.clone();
        let prepared = prepared.clone();
        self.run_service
            .custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    if AiRunState::from_persisted(&current.state) != Some(AiRunState::Running) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.state != "active"
                        || session.deleted_at.is_some()
                        || session.scope_kind != prepared.scope_kind
                        || session.scope_id != prepared.scope_id
                        || session.tenant_id != prepared.tenant_id
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let budget = tx
                        .find_by_id::<AiBudgetReservationRecord>(&prepared.budget_reservation_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if budget.session_id != lease.session_id().0
                        || budget.run_id != lease.run_id().0
                        || budget.attempt_id != lease.attempt_id()
                        || budget.lease_generation != lease.lease_generation()
                        || budget.provider_kind != "openai"
                        || budget.provider_model != prepared.provider_model
                        || budget.state != "reserved"
                        || budget.reconciled_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let egress = tx
                        .query::<AiEgressEventRecord>()
                        .filter(AiEgressEventRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(prepared.egress_decision_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if egress.run_id != Some(lease.run_id().0)
                        || egress.manifest_hash != prepared.egress_manifest_hash
                        || egress.capability != "model_inference"
                        || egress.outcome != "allow"
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    tx.insert::<AiProviderBackgroundSubmissionRecord>(
                        CreateAiProviderBackgroundSubmissionRecordInput {
                            id: prepared.submission_id,
                            submission_key: prepared.submission_key,
                            session_id: lease.session_id().0,
                            run_id: lease.run_id().0,
                            attempt_id: lease.attempt_id(),
                            lease_generation: lease.lease_generation(),
                            provider_kind: "openai".to_owned(),
                            provider_profile_id: prepared.provider_profile_id,
                            provider_model: prepared.provider_model,
                            maximum_output_tokens: i64::try_from(prepared.maximum_output_tokens)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
                            provider_store: None,
                            request_hash: prepared.request_hash,
                            budget_reservation_id: prepared.budget_reservation_id.0,
                            egress_decision_id: prepared.egress_decision_id,
                            egress_manifest_hash: prepared.egress_manifest_hash,
                            provider_response_id: None,
                            provider_status: None,
                            state: BackgroundSubmissionState::Prepared.as_str().to_owned(),
                            safe_error_code: None,
                            provider_created_at: None,
                            submitted_at: None,
                            reconciliation_owner: None,
                            reconciliation_generation: 0,
                            reconciliation_lease_expires_at: None,
                            reconciliation_next_attempt_at: None,
                            reconciliation_retry_count: 0,
                            reconciliation_deadline: None,
                            reconciliation_examine_after: 0,
                            reconciliation_failure_kinds: 0,
                            reconciled_at: None,
                            retrieval_egress_decision_id: None,
                            terminal_message_id: None,
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    let update = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(AiRunState::Running.as_str()),
                            UpdateAiRunRecordInput {
                                lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated = match update {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "provider-background".to_owned(),
                        action: "prepare_provider_background_submission".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: prepared.submission_id.to_string(),
                        outcome: "prepared".to_owned(),
                        reason_code: "exact_submission_bound".to_owned(),
                        correlation_id: prepared.submission_id.to_string(),
                        causation_id: Some(lease.run_id().0.to_string()),
                        policy_version: Some("provider-background-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    lease_from_record(&updated)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
