use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::Mac;
use secrecy::SecretString;
use time::OffsetDateTime;

use super::signature::HmacSha256;
use super::{OpenAiWebhookEventKind, OpenAiWebhookHeaders, OpenAiWebhookVerifier};
use crate::{AiError, AiSecretStore, SecretError, SecretRef};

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

fn fixture() -> (OpenAiWebhookVerifier, String) {
    let reference =
        SecretRef::parse("openai/webhook-test").expect("test secret reference should parse");
    let secret = "synthetic-webhook-secret".to_owned();
    let now =
        OffsetDateTime::from_unix_timestamp(2_000_000_000).expect("test timestamp should be valid");
    let verifier = OpenAiWebhookVerifier::new(
        "profile-openai",
        reference.clone(),
        Arc::new(TestSecrets(reference, secret.clone())),
        Arc::new(agql_auth::FixedClock::new(now)),
    )
    .expect("verifier should build");
    (verifier, secret)
}

fn signed_headers(
    secret: &str,
    event_id: &str,
    timestamp: i64,
    body: &[u8],
) -> OpenAiWebhookHeaders {
    let mut signed = format!("{event_id}.{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("synthetic secret should be accepted");
    mac.update(&signed);
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    OpenAiWebhookHeaders::new(event_id, timestamp.to_string(), format!("v1,{signature}"))
        .expect("synthetic headers should validate")
}

#[tokio::test]
async fn exact_signed_terminal_event_is_content_free_and_redacted() {
    let (verifier, secret) = fixture();
    let body = br#"{"id":"evt_background_1","type":"response.completed","created_at":1999999999,"data":{"id":"resp_background_1"},"ignored":"never persisted"}"#;
    let headers = signed_headers(&secret, "delivery_background_1", 2_000_000_000, body);
    let event = verifier
        .verify(&headers, body)
        .await
        .expect("exact signature should verify");
    assert_eq!(
        event.event_kind(),
        OpenAiWebhookEventKind::ResponseCompleted
    );
    assert_eq!(event.provider_response_id(), Some("resp_background_1"));
    assert_eq!(event.received_at(), 2_000_000_000);
    let debug = format!("{event:?} {headers:?} {verifier:?}");
    assert!(!debug.contains("profile-openai"));
    assert!(!debug.contains("evt_background_1"));
    assert!(!debug.contains("resp_background_1"));
    assert!(!debug.contains("synthetic-webhook-secret"));
    assert!(!debug.contains("never persisted"));
}

#[tokio::test]
async fn tampering_stale_delivery_and_missing_response_fail_closed() {
    let (verifier, secret) = fixture();
    let body = br#"{"id":"evt_background_2","type":"response.failed","created_at":1999999999,"data":{"id":"resp_background_2"}}"#;
    let headers = signed_headers(&secret, "delivery_background_2", 2_000_000_000, body);
    let mut tampered = body.to_vec();
    tampered.push(b' ');
    assert!(matches!(
        verifier.verify(&headers, &tampered).await,
        Err(AiError::Forbidden)
    ));

    let stale = signed_headers(&secret, "delivery_background_2", 1_999_999_000, body);
    assert!(matches!(
        verifier.verify(&stale, body).await,
        Err(AiError::Forbidden)
    ));

    let missing =
        br#"{"id":"evt_background_2","type":"response.failed","created_at":1999999999,"data":{}}"#;
    let headers = signed_headers(&secret, "delivery_background_2", 2_000_000_000, missing);
    assert!(matches!(
        verifier.verify(&headers, missing).await,
        Err(AiError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn rotating_signature_and_unsupported_event_are_bounded() {
    let (verifier, secret) = fixture();
    let body = br#"{"id":"evt_batch_1","type":"batch.completed","created_at":1999999999,"data":{"id":"batch_1"}}"#;
    let valid = signed_headers(&secret, "delivery_batch_1", 2_000_000_000, body);
    let headers = OpenAiWebhookHeaders::new(
        "delivery_batch_1",
        "2000000000",
        format!("v1,{} {}", STANDARD.encode([0_u8; 32]), valid.signature),
    )
    .expect("rotating signature header should validate");
    let event = verifier
        .verify(&headers, body)
        .await
        .expect("one rotating signature should verify");
    assert_eq!(event.event_kind(), OpenAiWebhookEventKind::Unsupported);
    assert_eq!(event.provider_response_id(), None);

    let reference = SecretRef::parse("openai/webhook-prefixed-test")
        .expect("test secret reference should parse");
    let prefixed_verifier = OpenAiWebhookVerifier::new(
        "profile-openai",
        reference.clone(),
        Arc::new(TestSecrets(
            reference,
            format!("whsec_{}", STANDARD.encode(secret.as_bytes())),
        )),
        Arc::new(agql_auth::FixedClock::new(
            OffsetDateTime::from_unix_timestamp(2_000_000_000)
                .expect("test timestamp should be valid"),
        )),
    )
    .expect("prefixed-secret verifier should build");
    let prefixed_headers = signed_headers(&secret, "delivery_batch_2", 2_000_000_000, body);
    prefixed_verifier
        .verify(&prefixed_headers, body)
        .await
        .expect("base64-prefixed OpenAI secret should verify");
}
