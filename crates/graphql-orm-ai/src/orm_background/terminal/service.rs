//! Service entrypoints and pre-commit authority/policy rehydration for OpenAI background terminals.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference, PrincipalReferenceKind};
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::TransactionError;
use time::Duration;

use crate::AiOrmBackend;
use crate::orm_provider_output::{
    AiProviderOutputLimits, BackgroundProviderOutputPreparation, prepare_background_provider_output,
};
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{AiBudgetReservationRecord, AiProviderBackgroundSubmissionRecord};
use crate::{
    AiBudgetAmounts, AiError, AiProviderUsageAccounting, AiProviderUsageObservation, AiRuntime,
    AiSessionAction, ProviderBackgroundStatus,
};

use super::super::graph::claim_scope;
use super::super::terminal_replay::validate_existing_background_terminal;
use super::super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundRetrievalObservation,
    AiOpenAiBackgroundTerminalOutcome, BackgroundSubmissionState, MAXIMUM_BACKGROUND_PRINCIPAL_AGE,
};
use super::validation::{
    background_terminal_identity, validate_observation_submission_binding,
    validate_terminal_budget_binding,
};

/// Atomic terminal consumer for one exactly retrieved OpenAI background
/// response.
///
/// Provider retrieval remains a separate service so a host can heartbeat and
/// schedule workers explicitly. This service rehydrates current authority,
/// settles immutable pricing, protects completed output, rechecks authority
/// and protection immediately before mutation, and commits the complete local
/// terminal graph in one generated-ORM state-machine transaction.
pub struct OrmAiOpenAiBackgroundTerminalService {
    database: Database<AiOrmBackend>,
    pub(super) worker_database: Database<AiOrmBackend>,
    pub(super) runtime: Arc<AiRuntime>,
    usage_accounting: Arc<dyn AiProviderUsageAccounting>,
    clock: Arc<dyn Clock>,
    output_limits: AiProviderOutputLimits,
    maximum_principal_age: Duration,
    maximum_transaction_retries: usize,
}

impl OrmAiOpenAiBackgroundTerminalService {
    /// Creates a terminal reconciliation service.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the accepted
    /// current-principal age is positive and no greater than one hour.
    pub fn new(
        database: Database<AiOrmBackend>,
        runtime: Arc<AiRuntime>,
        usage_accounting: Arc<dyn AiProviderUsageAccounting>,
        clock: Arc<dyn Clock>,
        output_limits: AiProviderOutputLimits,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        let database = crate::custody_field_policy::custody_database(database);
        if maximum_principal_age <= Duration::ZERO
            || maximum_principal_age > MAXIMUM_BACKGROUND_PRINCIPAL_AGE
        {
            return Err(AiError::InvalidConfiguration(
                "invalid OpenAI background terminal principal age".to_owned(),
            ));
        }
        Ok(Self {
            worker_database: crate::orm_webhooks::with_provider_webhook_receipt_policy(
                database.clone(),
                crate::AiTrustedWorkerEntityFallback::Deny,
            ),
            database,
            runtime,
            usage_accounting,
            clock,
            output_limits,
            maximum_principal_age,
            maximum_transaction_retries: 8,
        })
    }

    /// Chooses the access allowed outside the receipt grant when the host
    /// database has no entity policy. Ignored when one is installed.
    ///
    /// The terminal service otherwise grants itself only webhook receipt rows,
    /// so a host without an entity policy must opt in for it to commit.
    #[must_use]
    pub fn with_entity_fallback(mut self, fallback: crate::AiTrustedWorkerEntityFallback) -> Self {
        self.worker_database = crate::orm_webhooks::with_provider_webhook_receipt_policy(
            self.database.clone(),
            fallback,
        );
        self
    }

    /// Commits one authoritative terminal observation as a complete local
    /// graph.
    ///
    /// Completed responses become a protected assistant message. Failed,
    /// incomplete, and cancelled responses commit authoritative usage and a
    /// redacted terminal attempt without output. Exact retries validate and
    /// return the already-durable graph; conflicting matched receipt evidence
    /// closes the run as recovery-required without settling the uncertain
    /// budget.
    ///
    /// # Errors
    ///
    /// Fails closed for nonterminal or malformed observations, stale claims,
    /// current authority/protection changes, pricing mismatch, incomplete
    /// support graphs, receipt conflicts, output-protection failure, or
    /// persistence failure.
    pub async fn commit(
        &self,
        observation: &AiOpenAiBackgroundRetrievalObservation,
    ) -> Result<AiOpenAiBackgroundTerminalOutcome, AiError> {
        let status = observation.status();
        if !status.is_terminal() {
            return Err(AiError::InvalidInput(
                "nonterminal background observations cannot commit".to_owned(),
            ));
        }
        let usage = observation.usage().ok_or(AiError::ProviderFailed)?;
        let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
            &self.worker_database,
            &observation.claim.submission_id,
        )
        .await
        .map_err(|_| AiError::PersistenceFailed)?
        .ok_or(AiError::NotFound)?;
        validate_observation_submission_binding(&submission, &observation.claim)?;
        let budget = AiBudgetReservationRecord::find_by_id(
            &self.worker_database,
            &observation.claim.budget_reservation_id.0,
        )
        .await
        .map_err(|_| AiError::PersistenceFailed)?
        .ok_or(AiError::NotFound)?;
        validate_terminal_budget_binding(&budget, &observation.claim)?;
        let usage_observation = AiProviderUsageObservation::for_background_response(
            claim_scope(&observation.claim),
            observation.claim.provider_model.clone(),
            budget.pricing_policy_version.clone(),
            usage,
        );
        let actual = self.usage_accounting.settle(&usage_observation).await?;
        if actual.input_tokens != usage.input_tokens()
            || actual.output_tokens != usage.output_tokens()
            || actual.tool_units != 0
            || actual.image_units != 0
            || actual.runs != 1
        {
            return Err(AiError::ProviderFailed);
        }
        if BackgroundSubmissionState::from_persisted(&submission.state).is_some_and(|state| {
            matches!(
                state,
                BackgroundSubmissionState::Completed
                    | BackgroundSubmissionState::Failed
                    | BackgroundSubmissionState::Cancelled
            )
        }) {
            self.validate_terminal_replay(observation, actual).await?;
            return Ok(AiOpenAiBackgroundTerminalOutcome::AlreadyReconciled);
        }

        let policy = self.current_policy(&observation.claim).await?;
        let message_id =
            background_terminal_identity(observation.claim.submission_id, "assistant-message");
        let prepared_output = if status == ProviderBackgroundStatus::Completed {
            Some(
                prepare_background_provider_output(
                    self.runtime.content_protector().as_ref(),
                    &policy,
                    BackgroundProviderOutputPreparation {
                        message_id,
                        event_id: background_terminal_identity(
                            observation.claim.submission_id,
                            "session-event",
                        ),
                        inbox_event_id: background_terminal_identity(
                            observation.claim.submission_id,
                            "inbox-event",
                        ),
                        run_id: observation.claim.run_id,
                        attempt_id: observation.claim.attempt_id,
                        lease_generation: observation.claim.original_lease_generation,
                        provider_model: observation.claim.provider_model.clone(),
                        provider_response_id: observation.claim.provider_response_id.clone(),
                        budget_reservation_id: observation.claim.budget_reservation_id.0,
                        correlation_id: observation.claim.submission_id.to_string(),
                        owner_principal_kind: principal_kind(
                            &observation.claim.principal_reference,
                        ),
                        owner_subject: observation.claim.principal_reference.subject.clone(),
                        scope: claim_scope(&observation.claim),
                    },
                    observation.events(),
                    self.output_limits,
                )
                .await?,
            )
        } else {
            None
        };
        let current_policy = self.current_policy(&observation.claim).await?;
        if current_policy != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.maximum_transaction_retries {
            match self
                .commit_once(observation.clone(), prepared_output.clone(), actual, now)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(TransactionError::Retryable(_)) if retry < self.maximum_transaction_retries => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    async fn current_policy(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<crate::AiContentProtectionPolicy, AiError> {
        if !self.runtime.start_gate().is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let now = self.clock.now();
        let principal = self
            .runtime
            .resolve_current_principal(&claim.principal_reference)
            .await?;
        if principal.resolved_at() > now
            || now - principal.resolved_at() > self.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let scope = claim_scope(claim);
        if !self
            .runtime
            .access_policy()
            .can_access_scope(principal.principal(), &scope, AiSessionAction::Write)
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
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &scope)
            .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    async fn validate_terminal_replay(
        &self,
        observation: &AiOpenAiBackgroundRetrievalObservation,
        actual: AiBudgetAmounts,
    ) -> Result<(), AiError> {
        validate_existing_background_terminal(&self.worker_database, observation, actual)
            .await
            .map_err(map_transaction)
    }
}

fn principal_kind(reference: &PrincipalReference) -> String {
    match &reference.kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    }
}
