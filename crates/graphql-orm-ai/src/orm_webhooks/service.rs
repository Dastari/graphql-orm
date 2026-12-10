use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{InsertIfAbsentOutcome, TransactionError, TransactionMode};

use super::policy::with_provider_webhook_receipt_policy;
use super::types::{AiProviderWebhookReceiptOutcome, AiTrustedWorkerEntityFallback};
use crate::AiOrmBackend;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderWebhookReceiptRecord, CreateAiAuditEventRecordInput,
    CreateAiProviderWebhookReceiptRecordInput,
};
use crate::{AiError, OpenAiVerifiedWebhookEvent, OpenAiWebhookEventKind};

const MAXIMUM_TRANSACTION_RETRIES: u8 = 4;

/// ORM-backed content-free intake for verified OpenAI webhook envelopes.
///
/// Intake is deliberately separate from background response reconciliation.
/// It persists no raw webhook body or signature and does not look up, mutate,
/// heartbeat, complete, or recover a run. Supported response events enter
/// `pending_reconciliation`; unsupported but validly signed events are marked
/// ignored. A later worker must independently prove the exact original
/// run/attempt/fence/provider/profile/response/budget/egress bindings before
/// retrieving provider state or changing a run.
///
/// The service writes through an internal handle that grants it its receipt
/// rows (see [`AiTrustedWorkerEntityFallback`]). Recording also appends a
/// redacted audit row, which the host entity policy must allow; a host without
/// an entity policy opts in with [`Self::with_entity_fallback`].
#[derive(Clone)]
pub struct OrmAiProviderWebhookReceiptService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    worker_database: Database<AiOrmBackend>,
}

impl OrmAiProviderWebhookReceiptService {
    /// Creates a receipt service over the AI schema database.
    ///
    /// Outside its receipt rows the service uses the host entity policy, or
    /// refuses access when the database has none.
    pub fn new(database: Database<AiOrmBackend>) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            worker_database: with_provider_webhook_receipt_policy(
                database.clone(),
                AiTrustedWorkerEntityFallback::Deny,
            ),
            database,
        }
    }

    /// Chooses the access allowed outside the receipt grant when the host
    /// database has no entity policy. Ignored when one is installed.
    #[must_use]
    pub fn with_entity_fallback(mut self, fallback: AiTrustedWorkerEntityFallback) -> Self {
        self.worker_database =
            with_provider_webhook_receipt_policy(self.database.clone(), fallback);
        self
    }

    /// Returns the host database handle this service was built from, for
    /// host composition.
    ///
    /// The handle carries the host's own entity policy, not the service's
    /// internal receipt grant.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub const fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// Durably records one signature-verified content-free event envelope.
    ///
    /// The database atomically inserts on a SHA-256 key bound to provider
    /// family, logical profile, and provider event ID. Exact replays return
    /// [`AiProviderWebhookReceiptOutcome::AlreadyRecorded`]; a conflicting
    /// event under the same key fails closed. A first insert appends one
    /// redacted audit in the same transaction.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Conflict`] for a mismatched replay, or a redacted
    /// persistence error when the receipt and audit cannot commit atomically
    /// after the bounded serialization-retry limit.
    pub async fn record(
        &self,
        event: &OpenAiVerifiedWebhookEvent,
    ) -> Result<AiProviderWebhookReceiptOutcome, AiError> {
        for retry in 0..=MAXIMUM_TRANSACTION_RETRIES {
            match self.record_once(event).await {
                Ok(outcome) => return Ok(outcome),
                Err(TransactionError::Retryable(_)) if retry < MAXIMUM_TRANSACTION_RETRIES => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "receipt insertion passes the ORM transaction failure to the webhook deduplication and retry path"
    )]
    async fn record_once(
        &self,
        event: &OpenAiVerifiedWebhookEvent,
    ) -> Result<AiProviderWebhookReceiptOutcome, TransactionError> {
        let id = event.receipt_id();
        let receipt_key = event.receipt_key().to_owned();
        let provider_profile_id = event.provider_profile_id().to_owned();
        let provider_event_id = event.provider_event_id().to_owned();
        let provider_event_kind = event.event_kind().as_str().to_owned();
        let provider_response_id = event.provider_response_id().map(str::to_owned);
        let provider_created_at = event.provider_created_at();
        let received_at = event.received_at();
        let (state, safe_error_code, processed_at) = match event.event_kind() {
            OpenAiWebhookEventKind::Unsupported => (
                "ignored".to_owned(),
                Some("unsupported_event_kind".to_owned()),
                Some(received_at),
            ),
            _ => ("pending_reconciliation".to_owned(), None, None),
        };
        self.worker_database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let outcome = tx
                        .insert_if_absent::<AiProviderWebhookReceiptRecord>(
                            CreateAiProviderWebhookReceiptRecordInput {
                                id,
                                receipt_key: receipt_key.clone(),
                                provider_kind: "openai".to_owned(),
                                provider_profile_id: provider_profile_id.clone(),
                                provider_event_id: provider_event_id.clone(),
                                provider_event_kind: provider_event_kind.clone(),
                                provider_created_at,
                                provider_response_id: provider_response_id.clone(),
                                run_id: None,
                                attempt_id: None,
                                signature_verified: true,
                                state: state.clone(),
                                safe_error_code: safe_error_code.clone(),
                                received_at,
                                processed_at,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        InsertIfAbsentOutcome::Inserted(receipt) => {
                            if !valid_receipt_facts(
                                &receipt,
                                id,
                                &receipt_key,
                                &provider_profile_id,
                                &provider_event_id,
                                &provider_event_kind,
                                provider_created_at,
                                provider_response_id.as_deref(),
                            ) || receipt.run_id.is_some()
                                || receipt.attempt_id.is_some()
                                || receipt.state != state
                                || receipt.safe_error_code.as_deref() != safe_error_code.as_deref()
                                || receipt.received_at != received_at
                                || receipt.processed_at != processed_at
                                || receipt.row_version != 0
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                actor_principal_kind: "system".to_owned(),
                                actor_subject: "provider-webhook".to_owned(),
                                action: "record_provider_webhook".to_owned(),
                                resource_kind: "ai_provider_webhook_receipt".to_owned(),
                                resource_reference: receipt.id.to_string(),
                                outcome: if state == "ignored" {
                                    "ignored".to_owned()
                                } else {
                                    "pending".to_owned()
                                },
                                reason_code: if state == "ignored" {
                                    "unsupported_event_kind".to_owned()
                                } else {
                                    "verified_event_recorded".to_owned()
                                },
                                correlation_id: receipt.id.to_string(),
                                causation_id: None,
                                policy_version: Some("provider-webhook-v1".to_owned()),
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            Ok(AiProviderWebhookReceiptOutcome::Recorded)
                        }
                        InsertIfAbsentOutcome::AlreadyPresent(receipt) => {
                            if !valid_receipt_facts(
                                &receipt,
                                id,
                                &receipt_key,
                                &provider_profile_id,
                                &provider_event_id,
                                &provider_event_kind,
                                provider_created_at,
                                provider_response_id.as_deref(),
                            ) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            Ok(AiProviderWebhookReceiptOutcome::AlreadyRecorded)
                        }
                    }
                })
            })
            .await
    }
}

#[allow(clippy::too_many_arguments)]
fn valid_receipt_facts(
    receipt: &AiProviderWebhookReceiptRecord,
    receipt_id: graphql_orm::uuid::Uuid,
    receipt_key: &str,
    provider_profile_id: &str,
    provider_event_id: &str,
    provider_event_kind: &str,
    provider_created_at: i64,
    provider_response_id: Option<&str>,
) -> bool {
    receipt.id == receipt_id
        && receipt.receipt_key == receipt_key
        && receipt.provider_kind == "openai"
        && receipt.provider_profile_id == provider_profile_id
        && receipt.provider_event_id == provider_event_id
        && receipt.provider_event_kind == provider_event_kind
        && receipt.provider_created_at == provider_created_at
        && receipt.provider_response_id.as_deref() == provider_response_id
        && receipt.signature_verified
}
