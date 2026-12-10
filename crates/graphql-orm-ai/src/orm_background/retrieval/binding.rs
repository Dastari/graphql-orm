//! Transactional claim-graph validation and durable egress-decision CAS binding.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiEgressEventRecord, AiEgressEventRecordWhereInput,
    AiProviderBackgroundSubmissionRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};
use crate::{AiEgressManifest, AiError};

use super::super::graph::{
    exact_background_state, load_background_claim_graph, validate_active_reconciliation_record,
    validate_claim_graph, validate_current_reconciliation_claim,
};
use super::super::types::{AiOpenAiBackgroundReconciliationClaim, BackgroundSubmissionState};
use super::egress::validate_retrieval_egress_record;
use super::service::OrmAiOpenAiBackgroundRetrievalService;

impl OrmAiOpenAiBackgroundRetrievalService {
    pub(super) async fn validate_retrieval_claim(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<(), AiError> {
        let database = self.database.clone();
        let claim = claim.clone();
        let now = canonical_second(self.clock.now());
        let gate_epoch = self.runtime.start_gate().epoch_id();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_gate_epoch(tx, gate_epoch).await?;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, &claim, now)?;
                    if claim.retrieval_egress_decision_id.is_some() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let graph = load_background_claim_graph(tx, &current).await?;
                    validate_claim_graph(&claim, &graph)
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn bind_retrieval_egress(
        &self,
        claim: AiOpenAiBackgroundReconciliationClaim,
        manifest: AiEgressManifest,
        decision: crate::AiEgressDecision,
    ) -> Result<AiOpenAiBackgroundReconciliationClaim, AiError> {
        let database = self.database.clone();
        let now = canonical_second(self.clock.now());
        let gate_epoch = self.runtime.start_gate().epoch_id();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_gate_epoch(tx, gate_epoch).await?;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, &claim, now)?;
                    if claim.retrieval_egress_decision_id.is_some() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let graph = load_background_claim_graph(tx, &current).await?;
                    validate_claim_graph(&claim, &graph)?;
                    let egress = tx
                        .query::<AiEgressEventRecord>()
                        .filter(AiEgressEventRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(decision.id.0),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let [egress] = egress.as_slice() else {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    };
                    validate_retrieval_egress_record(
                        egress,
                        &manifest,
                        &decision,
                        &claim.principal_reference.subject,
                    )?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            exact_background_state(BackgroundSubmissionState::Reconciling.as_str()),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                retrieval_egress_decision_id: Some(Some(decision.id.0)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated = match outcome {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    validate_active_reconciliation_record(
                        &updated,
                        &claim.worker_id,
                        claim.reconciliation_generation,
                        Some(decision.id.0),
                        now,
                    )?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: claim.worker_id.clone(),
                        action: "bind_provider_background_retrieval_egress".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: updated.id.to_string(),
                        outcome: "authorized".to_owned(),
                        reason_code: "current_egress_allow_bound".to_owned(),
                        correlation_id: updated.id.to_string(),
                        causation_id: Some(updated.run_id.to_string()),
                        policy_version: Some(decision.policy_version.clone()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    let mut bound = claim;
                    bound.retrieval_egress_decision_id = Some(decision.id.0);
                    bound.row_version = updated.row_version;
                    Ok(bound)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
