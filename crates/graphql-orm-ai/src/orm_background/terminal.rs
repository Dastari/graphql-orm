//! Atomic terminal consumption and output persistence for OpenAI background responses.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference, PrincipalReferenceKind};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, TransactionError, TransactionMode,
};
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_provider_output::{
    AiProviderOutputLimits, BackgroundProviderOutputPreparation, prepare_background_provider_output,
};
use crate::orm_runs::{
    PreparedProviderOutput, append_terminal_run_event, canonical_second, exact_state,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiMessageBlockRecord, AiMessageRecord,
    AiProviderBackgroundSubmissionRecord, AiRunAttemptOutcomeRecord, AiRunCheckpointRecord,
    AiRunRecord, AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiAuditEventRecordInput, CreateAiMessageBlockRecordInput, CreateAiMessageRecordInput,
    CreateAiRunAttemptOutcomeRecordInput, CreateAiRunCheckpointRecordInput,
    CreateAiSessionEventRecordInput, UpdateAiProviderBackgroundSubmissionRecordInput,
    UpdateAiRunRecordInput, UpdateAiSessionRecordInput,
};
use crate::{
    AiBudgetAmounts, AiError, AiProviderUsageAccounting, AiProviderUsageObservation, AiRunId,
    AiRunState, AiRuntime, AiScope, AiSessionAction, ProviderBackgroundStatus,
};

use super::graph::{
    BackgroundClaimGraph, background_status_value, claim_scope, close_background_recovery,
    exact_background_state, load_background_claim_graph, validate_claim_graph,
    validate_current_reconciliation_claim,
};
use super::receipts::{
    close_duplicate_terminal_receipts, commit_matched_terminal_receipt, expected_receipt_kind,
    match_background_receipt,
};
use super::terminal_replay::validate_existing_background_terminal;
use super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundRetrievalObservation,
    AiOpenAiBackgroundTerminalOutcome, BackgroundSubmissionState, MAXIMUM_BACKGROUND_PRINCIPAL_AGE,
    MatchedBackgroundReceipt,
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
    worker_database: Database<AiOrmBackend>,
    runtime: Arc<AiRuntime>,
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

    #[allow(
        clippy::result_large_err,
        reason = "terminal result commits preserve the ORM failure for retry and replay classification"
    )]
    async fn commit_once(
        &self,
        observation: AiOpenAiBackgroundRetrievalObservation,
        prepared_output: Option<PreparedProviderOutput>,
        actual: AiBudgetAmounts,
        now: OffsetDateTime,
    ) -> Result<AiOpenAiBackgroundTerminalOutcome, TransactionError> {
        let database = self.worker_database.clone();
        let gate_epoch = self.runtime.start_gate().epoch_id();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_gate_epoch(tx, gate_epoch).await?;
                    let claim = &observation.claim;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, claim, now)?;
                    let graph = load_background_claim_graph(tx, &current).await?;
                    validate_claim_graph(claim, &graph)?;
                    let matched = match_background_receipt(tx, &current, 64).await?;
                    if matched.as_ref().is_some_and(|receipt| {
                        receipt.provider_event_kind != expected_receipt_kind(observation.status())
                    }) {
                        close_background_recovery(
                            tx,
                            &current,
                            &graph,
                            "provider_terminal_receipt_conflict",
                            now,
                        )
                        .await?;
                        return Ok(AiOpenAiBackgroundTerminalOutcome::RecoveryRequired);
                    }
                    let budget = tx
                        .find_by_id::<AiBudgetReservationRecord>(&claim.budget_reservation_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_terminal_budget_binding(&budget, claim)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    crate::orm_budget::commit_uncertain_background_budget(
                        tx,
                        &budget,
                        actual,
                        observation
                            .usage()
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                            .cached_input_tokens(),
                        now,
                    )
                    .await?;
                    commit_background_terminal_graph(
                        tx,
                        &current,
                        &graph,
                        matched.as_ref(),
                        observation.status(),
                        prepared_output,
                        now,
                    )
                    .await
                })
            })
            .await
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

pub(super) fn background_terminal_identity(submission_id: Uuid, purpose: &str) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/background-terminal/v1\0");
    hasher.update(submission_id.as_bytes());
    hasher.update([0]);
    hasher.update(purpose.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(id)
}

pub(super) fn validate_observation_submission_binding(
    submission: &AiProviderBackgroundSubmissionRecord,
    claim: &AiOpenAiBackgroundReconciliationClaim,
) -> Result<(), AiError> {
    if submission.id != claim.submission_id
        || submission.submission_key != claim.submission_key
        || submission.session_id != claim.session_id.0
        || submission.run_id != claim.run_id.0
        || submission.attempt_id != claim.attempt_id
        || submission.lease_generation != claim.original_lease_generation
        || submission.provider_kind != "openai"
        || submission.provider_profile_id != claim.provider_profile_id
        || submission.provider_model != claim.provider_model
        || u64::try_from(submission.maximum_output_tokens).ok() != Some(claim.maximum_output_tokens)
        || submission.provider_store != Some(claim.provider_store)
        || submission.provider_response_id.as_deref() != Some(claim.provider_response_id.as_str())
        || submission.provider_created_at != Some(claim.provider_created_at)
        || submission.request_hash != claim.request_hash
        || submission.budget_reservation_id != claim.budget_reservation_id.0
        || submission.egress_decision_id != claim.original_egress_decision_id
        || submission.egress_manifest_hash != claim.original_egress_manifest_hash
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_terminal_budget_binding(
    budget: &AiBudgetReservationRecord,
    claim: &AiOpenAiBackgroundReconciliationClaim,
) -> Result<(), AiError> {
    if budget.id != claim.budget_reservation_id.0
        || budget.session_id != claim.session_id.0
        || budget.run_id != claim.run_id.0
        || budget.attempt_id != claim.attempt_id
        || budget.lease_generation != claim.original_lease_generation
        || budget.provider_kind != "openai"
        || budget.provider_model != claim.provider_model
        || budget.pricing_policy_version.trim().is_empty()
        || budget.pricing_policy_version.len() > 256
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

async fn commit_background_terminal_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    graph: &BackgroundClaimGraph,
    matched_receipt: Option<&MatchedBackgroundReceipt>,
    status: ProviderBackgroundStatus,
    prepared_output: Option<PreparedProviderOutput>,
    now: OffsetDateTime,
) -> Result<AiOpenAiBackgroundTerminalOutcome, OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&submission.run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if run.state != AiRunState::WaitingProvider.as_str()
        || run.attempt_id != Some(submission.attempt_id)
        || run.lease_generation != submission.lease_generation
        || run.lease_owner.is_some()
        || run.lease_expires_at.is_some()
        || run.lease_heartbeat_at.is_some()
        || run.next_attempt_at.is_some()
        || run.error_code.is_some()
        || run.latest_checkpoint_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let (run_state, submission_state, outcome_code, safe_error_code) = match status {
        ProviderBackgroundStatus::Completed => (
            AiRunState::Completed,
            BackgroundSubmissionState::Completed,
            "provider_response_completed",
            None,
        ),
        ProviderBackgroundStatus::Failed => (
            AiRunState::Failed,
            BackgroundSubmissionState::Failed,
            "provider_response_failed",
            Some("provider_response_failed"),
        ),
        ProviderBackgroundStatus::Incomplete => (
            AiRunState::Failed,
            BackgroundSubmissionState::Failed,
            "provider_response_incomplete",
            Some("provider_response_incomplete"),
        ),
        ProviderBackgroundStatus::Cancelled => (
            AiRunState::Cancelled,
            BackgroundSubmissionState::Cancelled,
            "provider_response_cancelled",
            Some("provider_response_cancelled"),
        ),
        ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    let message_id = prepared_output.as_ref().map(|output| output.message_id);
    if (status == ProviderBackgroundStatus::Completed) != message_id.is_some() {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(output) = prepared_output {
        persist_background_provider_output(tx, submission, &run, output, now).await?;
    }
    // A stored background response stays at the provider whatever its
    // terminal status, so it joins the stored-response ledger.
    if submission.provider_store == Some(true)
        && let Some(response_id) = submission.provider_response_id.as_deref()
    {
        crate::orm_session_retention::record_retained_provider_response(
            tx,
            run.session_id,
            &submission.provider_kind,
            &submission.provider_profile_id,
            response_id,
            now.unix_timestamp(),
        )
        .await?;
    }
    let run_update = tx
        .compare_and_swap::<AiRunRecord>(
            &run.id,
            run.row_version,
            exact_state(AiRunState::WaitingProvider.as_str()),
            UpdateAiRunRecordInput {
                state: Some(run_state.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(safe_error_code.map(str::to_owned)),
                latest_checkpoint_id: Some(message_id),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(run_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let submission_update = tx
        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
            &submission.id,
            submission.row_version,
            exact_background_state(BackgroundSubmissionState::Reconciling.as_str()),
            UpdateAiProviderBackgroundSubmissionRecordInput {
                provider_status: Some(Some(background_status_value(status).to_owned())),
                state: Some(submission_state.as_str().to_owned()),
                safe_error_code: Some(safe_error_code.map(str::to_owned)),
                reconciliation_owner: Some(None),
                reconciliation_lease_expires_at: Some(None),
                reconciliation_next_attempt_at: Some(None),
                reconciled_at: Some(Some(now.unix_timestamp())),
                terminal_message_id: Some(message_id),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    let updated_submission = match submission_update {
        ConditionalUpdateOutcome::Updated(updated) => updated,
        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    if updated_submission.state != submission_state.as_str()
        || updated_submission.provider_status.as_deref() != Some(background_status_value(status))
        || updated_submission.safe_error_code.as_deref() != safe_error_code
        || updated_submission.reconciled_at != Some(now.unix_timestamp())
        || updated_submission.terminal_message_id != message_id
        || updated_submission.reconciliation_owner.is_some()
        || updated_submission.reconciliation_lease_expires_at.is_some()
        || updated_submission.reconciliation_next_attempt_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(receipt) = matched_receipt {
        commit_matched_terminal_receipt(tx, submission, receipt, status, now).await?;
    }
    close_duplicate_terminal_receipts(tx, submission, status, now, 64).await?;
    tx.insert::<AiRunAttemptOutcomeRecord>(CreateAiRunAttemptOutcomeRecordInput {
        attempt_id: submission.attempt_id,
        run_id: submission.run_id,
        lease_generation: submission.lease_generation,
        worker_id: graph.attempt_worker_id.clone(),
        final_state: run_state.as_str().to_owned(),
        outcome_code: outcome_code.to_owned(),
        provider_response_id: submission.provider_response_id.clone(),
        finished_at: now.unix_timestamp(),
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_terminal_run_event(tx, &run, run_state, Some(outcome_code), now).await?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: submission
            .reconciliation_owner
            .clone()
            .unwrap_or_else(|| "provider-background".to_owned()),
        action: "commit_provider_background_terminal".to_owned(),
        resource_kind: "ai_provider_background_submission".to_owned(),
        resource_reference: submission.id.to_string(),
        outcome: submission_state.as_str().to_owned(),
        reason_code: outcome_code.to_owned(),
        correlation_id: submission.id.to_string(),
        causation_id: Some(submission.run_id.to_string()),
        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(match status {
        ProviderBackgroundStatus::Completed => AiOpenAiBackgroundTerminalOutcome::Completed {
            message_id: message_id
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        },
        ProviderBackgroundStatus::Failed | ProviderBackgroundStatus::Incomplete => {
            AiOpenAiBackgroundTerminalOutcome::Failed
        }
        ProviderBackgroundStatus::Cancelled => AiOpenAiBackgroundTerminalOutcome::Cancelled,
        ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    })
}

async fn persist_background_provider_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    run: &AiRunRecord,
    output: PreparedProviderOutput,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let session = tx
        .find_by_id::<AiSessionRecord>(&submission.session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if output.blocks.is_empty()
        || output.message_id != background_terminal_identity(submission.id, "assistant-message")
        || output.event_id != background_terminal_identity(submission.id, "session-event")
        || output.inbox_event_id != background_terminal_identity(submission.id, "inbox-event")
        || output.provider_kind != "openai"
        || output.provider_model != submission.provider_model
        || output.provider_response_id.as_deref() != submission.provider_response_id.as_deref()
        || output.budget_reservation_id != submission.budget_reservation_id
        || output.correlation_id != submission.id.to_string()
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != output.expected_owner_principal_kind
        || session.owner_subject != output.expected_owner_subject
        || session.scope_kind != output.expected_scope_kind
        || session.scope_id != output.expected_scope_id
        || session.tenant_id != output.expected_tenant_id
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let expected_checkpoint_hash = crate::orm_runs::final_output_checkpoint_hash(
        AiRunId(submission.run_id),
        submission.attempt_id,
        submission.lease_generation,
        output.message_id,
        submission.provider_response_id.as_deref(),
        submission.budget_reservation_id,
    );
    if output.checkpoint_hash != expected_checkpoint_hash {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let message_sequence = session
        .message_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let event_sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if !matches!(
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(message_sequence),
                stream_head: Some(event_sequence),
                last_activity_at: Some(now.unix_timestamp()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
        id: output.message_id,
        session_id: session.id,
        sequence: message_sequence,
        message_role: "assistant".to_owned(),
        author_principal_kind: None,
        author_subject: None,
        client_message_id: None,
        content_hash: None,
        run_id: Some(submission.run_id),
        provider_kind: Some(output.provider_kind),
        provider_model: Some(output.provider_model),
        protected_preview: Some(output.protected_preview),
        block_count: i64::try_from(output.blocks.len())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
        completion_state: "complete".to_owned(),
        finalized_at: Some(now.unix_timestamp()),
        content_purged_at: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
        id: output.message_id,
        run_id: submission.run_id,
        attempt_id: submission.attempt_id,
        lease_generation: submission.lease_generation,
        checkpoint_kind: "assistant_output_persisted".to_owned(),
        provider_response_id: output.provider_response_id,
        budget_reservation_id: Some(submission.budget_reservation_id),
        assistant_message_id: Some(output.message_id),
        protected_state: None,
        checkpoint_hash: output.checkpoint_hash,
    })
    .await
    .map_err(OrmPublicError::from)?;
    for (block_index, block) in output.blocks.into_iter().enumerate() {
        tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
            id: block.id,
            message_id: output.message_id,
            block_index: i64::try_from(block_index)
                .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
            block_kind: block.kind,
            protected_content: block.protected_content,
            byte_count: block.byte_count,
            line_count: block.line_count,
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: output.event_id,
        session_id: session.id,
        sequence: event_sequence,
        event_type: "assistant_message_completed".to_owned(),
        run_id: Some(submission.run_id),
        causation_id: Some(run.input_message_id.to_string()),
        correlation_id: output.correlation_id,
        protected_payload: output.protected_event,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(crate::AiSessionWakeup {
        session_id: session.id,
        sequence: event_sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: output.inbox_event_id,
            principal_kind: output.expected_owner_principal_kind,
            principal_subject: output.expected_owner_subject,
            scope: AiScope {
                kind: output.expected_scope_kind,
                id: output.expected_scope_id,
                tenant_id: output.expected_tenant_id,
            },
            session_id: session.id,
            event_type: "assistant_message_completed".to_owned(),
            protected_payload: output.protected_inbox_event,
            created_at: now.unix_timestamp(),
        },
    )
    .await?;
    Ok(())
}
