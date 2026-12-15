//! Service entrypoint and orchestrated retrieval flow for OpenAI background responses.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;

use crate::AiOrmBackend;
use crate::{
    AiEgressDecisionAudit, AiError, AiRuntime, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderKind,
};

#[cfg(doc)]
use super::super::OrmAiOpenAiBackgroundReconciliationService;
use super::super::graph::claim_scope;
use super::super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundRetrievalAttempt,
    AiOpenAiBackgroundRetrievalLimits, AiOpenAiBackgroundRetrievalObservation,
    AiOpenAiBackgroundRetrievalRoute, BackgroundRetrievalFailureDisposition,
};
use super::classification::{
    background_retrieval_failure, classify_background_retrieval_error, retrieval_timeout,
};

/// Current-authority, exact-egress OpenAI background retrieval service.
///
/// This service can bind and perform one bounded fixed-destination GET for an
/// exact reconciliation claim. It cannot select webhook content, settle
/// budget, protect or persist output, or mutate the parked run terminally.
pub struct OrmAiOpenAiBackgroundRetrievalService {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) runtime: Arc<AiRuntime>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) route: AiOpenAiBackgroundRetrievalRoute,
    pub(super) limits: AiOpenAiBackgroundRetrievalLimits,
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
        let adapter = self
            .runtime
            .provider_adapter(&ProviderKind::OpenAi, &claim.provider_profile_id)
            .cloned()
            .ok_or(AiError::EgressDenied)?;
        let scope = claim_scope(claim);
        self.require_current_authority(claim, &scope).await?;

        let manifest = self.retrieval_manifest(claim)?;
        let decision = self
            .runtime
            .authorize_durable_egress(&claim.principal_reference, &manifest)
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
                .retrieve_provider_background(&adapter, binding, context),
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
}
