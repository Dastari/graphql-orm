use std::sync::Arc;

use agql_auth::FixedClock;
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use hmac::{Hmac, Mac};
use secrecy::SecretString;
use sha2::Sha256;
use time::OffsetDateTime;

use super::tests_support::database;
use super::{
    AiProviderWebhookReceiptOutcome, AiTrustedWorkerEntityFallback,
    OrmAiProviderWebhookReceiptService,
};
use crate::persistence::{AiAuditEventRecord, AiProviderWebhookReceiptRecord};
use crate::{
    AiError, AiSecretStore, OpenAiVerifiedWebhookEvent, OpenAiWebhookHeaders,
    OpenAiWebhookVerifier, SecretError, SecretRef,
};

struct TestSecrets(SecretRef, String);

#[async_trait]
impl AiSecretStore for TestSecrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        if reference == &self.0 {
            Ok(SecretString::from(self.1.clone()))
        } else {
            Err(SecretError::Unavailable)
        }
    }

    async fn put(
        &self,
        _reference: Option<&SecretRef>,
        _value: SecretString,
    ) -> Result<SecretRef, SecretError> {
        Err(SecretError::ReadOnly)
    }

    async fn delete(&self, _reference: &SecretRef) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly)
    }
}

async fn verified_event_at(
    event_type: &str,
    event_id: &str,
    received_at: i64,
) -> OpenAiVerifiedWebhookEvent {
    let reference = SecretRef::parse("openai/webhook-receipt-test")
        .expect("test secret reference should parse");
    let secret = "synthetic-webhook-secret";
    let now =
        OffsetDateTime::from_unix_timestamp(received_at).expect("test timestamp should be valid");
    let verifier = OpenAiWebhookVerifier::new(
        "profile-openai",
        reference.clone(),
        Arc::new(TestSecrets(reference, secret.to_owned())),
        Arc::new(FixedClock::new(now)),
    )
    .expect("verifier should build");
    let response_data = if event_type.starts_with("response.") {
        r#"{"id":"resp_background_1"}"#
    } else {
        r#"{"id":"batch_1"}"#
    };
    let body = format!(
        r#"{{"id":"{event_id}","type":"{event_type}","created_at":1999999999,"data":{response_data}}}"#
    );
    let delivery_id = format!("delivery-{event_id}");
    let timestamp = received_at.to_string();
    let mut signed = format!("{delivery_id}.{timestamp}.").into_bytes();
    signed.extend_from_slice(body.as_bytes());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .expect("synthetic secret should be accepted");
    mac.update(&signed);
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    let headers = OpenAiWebhookHeaders::new(delivery_id, timestamp, format!("v1,{signature}"))
        .expect("headers should validate");
    verifier
        .verify(&headers, body.as_bytes())
        .await
        .expect("event should verify")
}

async fn verified_event(event_type: &str, event_id: &str) -> OpenAiVerifiedWebhookEvent {
    verified_event_at(event_type, event_id, 2_000_000_000).await
}

/// A default-built service on a database without an entity policy cannot
/// append its audit row, so recording fails and commits nothing.
#[tokio::test]
async fn default_receipt_service_without_host_policy_fails_closed() {
    let database = database().await;
    assert!(database.entity_policy().is_none());
    let service = OrmAiProviderWebhookReceiptService::new(database.clone());
    let event = verified_event("response.completed", "evt_receipt_closed").await;
    let error = service
        .record(&event)
        .await
        .expect_err("recording must fail without a host policy or opt-in");
    assert!(
        matches!(error, AiError::Forbidden | AiError::PersistenceFailed),
        "{error:?}"
    );
    let (receipts, audits) = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let receipts = tx
                    .query::<AiProviderWebhookReceiptRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let audits = tx
                    .query::<AiAuditEventRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((receipts, audits))
            })
        })
        .await
        .expect("receipt facts should load");
    assert!(receipts.is_empty(), "the receipt insert must roll back");
    assert!(audits.is_empty());
}

#[tokio::test]
async fn concurrent_exact_replay_inserts_one_receipt_and_audit() {
    let database = database().await;
    let service = OrmAiProviderWebhookReceiptService::new(database.clone())
        .with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository);
    let event = verified_event("response.completed", "evt_receipt_1").await;
    let first_service = service.clone();
    let first_event = event.clone();
    let second_service = service.clone();
    let second_event = event.clone();
    let (first, second) = tokio::join!(
        first_service.record(&first_event),
        second_service.record(&second_event)
    );
    let outcomes = [
        first.expect("first intake should succeed"),
        second.expect("second intake should succeed"),
    ];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, AiProviderWebhookReceiptOutcome::Recorded))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, AiProviderWebhookReceiptOutcome::AlreadyRecorded))
            .count(),
        1
    );
    let (receipts, audits) = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let receipts = tx
                    .query::<AiProviderWebhookReceiptRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let audits = tx
                    .query::<AiAuditEventRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((receipts, audits))
            })
        })
        .await
        .expect("receipt facts should load");
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].state, "pending_reconciliation");
    assert_eq!(
        receipts[0].provider_response_id.as_deref(),
        Some("resp_background_1")
    );
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].reason_code, "verified_event_recorded");
}

#[tokio::test]
async fn unsupported_signed_event_is_durably_ignored_without_provider_reference() {
    let database = database().await;
    let service = OrmAiProviderWebhookReceiptService::new(database.clone())
        .with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository);
    let event = verified_event("batch.completed", "evt_receipt_ignored").await;
    assert_eq!(
        service.record(&event).await.expect("intake should succeed"),
        AiProviderWebhookReceiptOutcome::Recorded
    );
    let receipt = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderWebhookReceiptRecord>()
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("receipt should load")
        .into_iter()
        .next()
        .expect("receipt should exist");
    assert_eq!(receipt.state, "ignored");
    assert_eq!(
        receipt.safe_error_code.as_deref(),
        Some("unsupported_event_kind")
    );
    assert!(receipt.provider_response_id.is_none());
    assert_eq!(receipt.processed_at, Some(2_000_000_000));
}

#[tokio::test]
async fn later_exact_redelivery_preserves_first_receipt_and_conflicts_on_changed_facts() {
    let database = database().await;
    let service = OrmAiProviderWebhookReceiptService::new(database.clone())
        .with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository);
    let first = verified_event_at("response.completed", "evt_receipt_replay", 2_000_000_000).await;
    let later = verified_event_at("response.completed", "evt_receipt_replay", 2_000_000_060).await;
    assert_eq!(
        service
            .record(&first)
            .await
            .expect("first intake should succeed"),
        AiProviderWebhookReceiptOutcome::Recorded
    );
    assert_eq!(
        service
            .record(&later)
            .await
            .expect("later exact redelivery should succeed"),
        AiProviderWebhookReceiptOutcome::AlreadyRecorded
    );

    let changed = verified_event_at("response.failed", "evt_receipt_replay", 2_000_000_060).await;
    assert!(matches!(
        service.record(&changed).await,
        Err(AiError::Conflict)
    ));

    let receipt = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiProviderWebhookReceiptRecord>()
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("receipt should load")
        .into_iter()
        .next()
        .expect("receipt should exist");
    assert_eq!(receipt.received_at, 2_000_000_000);
    assert_eq!(receipt.provider_event_kind, "response_completed");
}
