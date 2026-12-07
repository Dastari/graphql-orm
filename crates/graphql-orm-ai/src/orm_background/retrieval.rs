//! Current-authority, exact-egress OpenAI background-response retrieval service.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::{Duration, OffsetDateTime};

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiEgressEventRecord, AiEgressEventRecordWhereInput,
    AiProviderBackgroundSubmissionRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};
use crate::{
    AI_EGRESS_RETENTION_PROVIDER_RESPONSE, AiDataSourceRef, AiDestinationTrust, AiEgressCapability,
    AiEgressDecisionAudit, AiEgressManifest, AiError, AiRuntime, AiScope, AiSessionAction,
    AiSourceTrust, DataClassification, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderError, ProviderKind,
};

#[cfg(doc)]
use super::OrmAiOpenAiBackgroundReconciliationService;
use super::graph::{
    claim_scope, exact_background_state, load_background_claim_graph,
    validate_active_reconciliation_record, validate_claim_graph,
    validate_current_reconciliation_claim,
};
use super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundRetrievalAttempt,
    AiOpenAiBackgroundRetrievalFailure, AiOpenAiBackgroundRetrievalLimits,
    AiOpenAiBackgroundRetrievalObservation, AiOpenAiBackgroundRetrievalRoute,
    BackgroundRetrievalFailureDisposition, BackgroundSubmissionState,
};

/// Current-authority, exact-egress OpenAI background retrieval service.
///
/// This service can bind and perform one bounded fixed-destination GET for an
/// exact reconciliation claim. It cannot select webhook content, settle
/// budget, protect or persist output, or mutate the parked run terminally.
pub struct OrmAiOpenAiBackgroundRetrievalService {
    database: Database<AiOrmBackend>,
    runtime: Arc<AiRuntime>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    clock: Arc<dyn Clock>,
    route: AiOpenAiBackgroundRetrievalRoute,
    limits: AiOpenAiBackgroundRetrievalLimits,
}

impl OrmAiOpenAiBackgroundRetrievalService {
    /// Creates an exact-reference OpenAI background retrieval service.
    ///
    /// The egress audit must durably include the generated-ORM decision event
    /// in this same database before the service can bind transport authority.
    pub fn new(
        database: Database<AiOrmBackend>,
        runtime: Arc<AiRuntime>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        route: AiOpenAiBackgroundRetrievalRoute,
        limits: AiOpenAiBackgroundRetrievalLimits,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            runtime,
            egress_audit,
            clock,
            route,
            limits,
        }
    }

    /// Freshly authorizes and retrieves one exact bound OpenAI response.
    ///
    /// The service revalidates the complete durable claim graph, rehydrates
    /// the current principal, proves scope/session write access and a ready
    /// content-protection policy, audits a new exact egress decision, and
    /// CAS-binds that allow before provider I/O. The adapter receives no URL
    /// and uses a request timeout strictly shorter than the remaining claim.
    ///
    /// A successful return remains in-memory only. No budget, receipt,
    /// transcript, attempt, submission terminal state, or run state is
    /// mutated by this method.
    ///
    /// # Errors
    ///
    /// Fails closed for runtime readiness, a stale or malformed claim,
    /// profile/destination mismatch, stale principal, current access,
    /// protection or egress denial, failed egress audit/binding, insufficient
    /// lease time, provider transport error, or malformed/oversized response.
    pub async fn retrieve(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<AiOpenAiBackgroundRetrievalObservation, AiError> {
        match self.retrieve_classified(claim).await? {
            AiOpenAiBackgroundRetrievalAttempt::Observed(observation) => Ok(observation),
            AiOpenAiBackgroundRetrievalAttempt::Retryable(_)
            | AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(_) => {
                Err(AiError::ProviderFailed)
            }
        }
    }

    /// Freshly authorizes and classifies one exact bound OpenAI response
    /// retrieval.
    ///
    /// This is the lifecycle-aware form of [`Self::retrieve`]. Once exact
    /// egress is durably bound, provider timeout, rate limiting, and temporary
    /// unavailability return a private retryable proof. Credential,
    /// configuration, validation, capability, and rejection failures return a
    /// private recovery-required proof. Callers must pass either proof to
    /// [`OrmAiOpenAiBackgroundReconciliationService::handle_retrieval_failure`].
    ///
    /// No provider diagnostic or response content is retained in a failure
    /// proof.
    ///
    /// # Errors
    ///
    /// Returns an error before provider I/O for runtime readiness, a stale or
    /// malformed claim, profile/destination mismatch, stale principal,
    /// current access, protection or egress denial, failed egress
    /// audit/binding, or insufficient lease time.
    pub async fn retrieve_classified(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<AiOpenAiBackgroundRetrievalAttempt, AiError> {
        if !self.runtime.start_gate().is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        self.validate_retrieval_claim(claim).await?;
        if claim.provider_profile_id != self.route.provider_profile_id
            || claim.original_egress_destination != self.route.destination
        {
            return Err(AiError::EgressDenied);
        }
        let scope = claim_scope(claim);
        self.require_current_authority(claim, &scope).await?;

        let manifest = self.retrieval_manifest(claim)?;
        let decision = self
            .runtime
            .authorize_egress(&claim.principal_reference, &manifest)
            .await?;
        self.egress_audit.record(&manifest, &decision).await?;
        let proof = decision.authorize(&manifest)?;
        self.require_current_authority(claim, &scope).await?;
        let bound = self
            .bind_retrieval_egress(claim.clone(), manifest.clone(), decision)
            .await?;

        let now = self.clock.now();
        let request_timeout = retrieval_timeout(
            now,
            bound.reconciliation_lease_expires_at,
            self.limits.maximum_request_timeout,
        )?;
        let binding = ProviderBackgroundRetrievalBinding::new(
            bound.submission_id,
            bound.submission_key.clone(),
            bound.provider_profile_id.clone(),
            bound.provider_response_id.clone(),
            bound.provider_created_at,
            bound.provider_model.clone(),
            bound.maximum_output_tokens,
            bound.provider_store,
            self.limits.maximum_response_bytes,
            self.limits.maximum_visible_bytes,
            self.limits.maximum_output_items,
            self.limits.maximum_content_items,
            request_timeout,
        )
        .map_err(|_| AiError::ProviderFailed)?;
        let context = ProviderBackgroundRetrievalContext::new(manifest, proof)
            .map_err(|_| AiError::EgressDenied)?;
        let observation = match tokio::time::timeout(
            request_timeout,
            self.runtime
                .retrieve_provider_background(&ProviderKind::OpenAi, binding, context),
        )
        .await
        {
            Err(_) => {
                return Ok(AiOpenAiBackgroundRetrievalAttempt::Retryable(
                    background_retrieval_failure(
                        bound,
                        BackgroundRetrievalFailureDisposition::Retryable,
                        "provider_response_retrieval_timeout",
                    ),
                ));
            }
            Ok(Err(error)) => return Ok(classify_background_retrieval_error(bound, &error)),
            Ok(Ok(observation)) => observation,
        };
        Ok(AiOpenAiBackgroundRetrievalAttempt::Observed(
            AiOpenAiBackgroundRetrievalObservation {
                claim: bound,
                observation,
            },
        ))
    }

    async fn require_current_authority(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
        scope: &AiScope,
    ) -> Result<(), AiError> {
        let now = self.clock.now();
        let principal = self
            .runtime
            .resolve_current_principal(&claim.principal_reference)
            .await?;
        if principal.resolved_at() > now
            || now - principal.resolved_at() > self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .runtime
            .access_policy()
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    claim.session_id,
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let protection = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), scope)
            .await?;
        if !protection.ready || protection.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(())
    }

    fn retrieval_manifest(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<AiEgressManifest, AiError> {
        let estimated_bytes = u64::try_from(claim.provider_response_id.len())
            .map_err(|_| AiError::InvalidConfiguration("response ID is too large".to_owned()))?;
        Ok(AiEgressManifest {
            provider_profile_id: self.route.provider_profile_id.clone(),
            provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
            model: claim.provider_model.clone(),
            destination: self.route.destination.clone(),
            destination_trust: AiDestinationTrust::ManagedProvider,
            capability: AiEgressCapability::ModelInference,
            scope: claim_scope(claim),
            session_id: Some(claim.session_id),
            run_id: Some(claim.run_id),
            sources: vec![AiDataSourceRef {
                kind: "provider_response".to_owned(),
                reference: ProviderBackgroundRetrievalBinding::source_reference(
                    claim.submission_id,
                    &claim.provider_response_id,
                ),
                classification: claim.original_maximum_classification,
                trust: AiSourceTrust::ExternalUntrusted,
            }],
            estimated_bytes,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: "background_response_retrieval".to_owned(),
            retention: AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
            residency: self.route.residency.clone(),
            policy_version: self.route.policy_version.clone(),
            consent_reference: self.route.consent_reference.clone(),
        })
    }

    async fn validate_retrieval_claim(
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

    async fn bind_retrieval_egress(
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

fn validate_retrieval_egress_record(
    record: &AiEgressEventRecord,
    manifest: &AiEgressManifest,
    decision: &crate::AiEgressDecision,
    expected_principal_subject: &str,
) -> Result<(), OrmPublicError> {
    if record.id != decision.id.0
        || record.run_id != manifest.run_id.map(|run_id| run_id.0)
        || record.principal_subject != decision.principal_subject
        || record.principal_subject != expected_principal_subject
        || record.scope_kind != manifest.scope.kind
        || record.scope_id != manifest.scope.id
        || record.manifest_hash != decision.manifest_hash
        || record.manifest_hash != manifest.stable_hash()
        || record.destination != manifest.destination
        || record.capability != "model_inference"
        || record.classification != classification_value(manifest.maximum_classification())
        || record.outcome != "allow"
        || record.reason_code != "allowed"
        || record.policy_version != decision.policy_version
        || u64::try_from(record.estimated_bytes).ok() != Some(manifest.estimated_bytes)
        || record.estimated_tokens != 0
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

fn classification_value(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}

fn retrieval_timeout(
    now: OffsetDateTime,
    claim_expiry: OffsetDateTime,
    configured_maximum: Duration,
) -> Result<std::time::Duration, AiError> {
    let remaining = claim_expiry - now;
    let safety_margin = Duration::milliseconds(1);
    if remaining <= safety_margin {
        return Err(AiError::Conflict);
    }
    let timeout = std::cmp::min(configured_maximum, remaining - safety_margin);
    if timeout <= Duration::ZERO {
        return Err(AiError::Conflict);
    }
    Ok(timeout.unsigned_abs())
}

fn classify_background_retrieval_error(
    claim: AiOpenAiBackgroundReconciliationClaim,
    error: &ProviderError,
) -> AiOpenAiBackgroundRetrievalAttempt {
    match error {
        ProviderError::RateLimited => {
            AiOpenAiBackgroundRetrievalAttempt::Retryable(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::Retryable,
                "provider_response_retrieval_rate_limited",
            ))
        }
        ProviderError::Unavailable => {
            AiOpenAiBackgroundRetrievalAttempt::Retryable(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::Retryable,
                "provider_response_retrieval_unavailable",
            ))
        }
        ProviderError::CredentialUnavailable => {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::RecoveryRequired,
                "provider_response_credential_unavailable",
            ))
        }
        #[cfg(feature = "provider-codex-app-server")]
        ProviderError::CodexVersionRefused(_) => {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::RecoveryRequired,
                "provider_response_retrieval_rejected",
            ))
        }
        ProviderError::InvalidConfiguration(_)
        | ProviderError::InvalidEndpointPath(_)
        | ProviderError::InvalidRequest
        | ProviderError::EgressDenied
        | ProviderError::BudgetDenied
        | ProviderError::Unsupported
        | ProviderError::Rejected
        | ProviderError::ToolSourceUnavailable
        | ProviderError::StatelessNativeItemRejected
        | ProviderError::NewlyBoundTurnRejected(_)
        | ProviderError::RetainedTurnRejected(_)
        | ProviderError::Cancelled
        | ProviderError::Classified(_) => {
            AiOpenAiBackgroundRetrievalAttempt::RecoveryRequired(background_retrieval_failure(
                claim,
                BackgroundRetrievalFailureDisposition::RecoveryRequired,
                "provider_response_retrieval_rejected",
            ))
        }
    }
}

fn background_retrieval_failure(
    claim: AiOpenAiBackgroundReconciliationClaim,
    disposition: BackgroundRetrievalFailureDisposition,
    safe_error_code: &'static str,
) -> AiOpenAiBackgroundRetrievalFailure {
    AiOpenAiBackgroundRetrievalFailure {
        claim,
        disposition,
        safe_error_code,
    }
}
