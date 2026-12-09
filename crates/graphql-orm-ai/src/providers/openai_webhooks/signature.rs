use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use super::OpenAiWebhookHeaders;
use crate::AiError;

const MAXIMUM_SIGNATURES: usize = 8;
const MAXIMUM_WEBHOOK_SECRET_BYTES: usize = 4_096;

pub(super) type HmacSha256 = Hmac<Sha256>;

pub(super) fn verify_signature(
    headers: &OpenAiWebhookHeaders,
    raw_body: &[u8],
    exposed_secret: &[u8],
) -> Result<(), AiError> {
    if exposed_secret.is_empty() || exposed_secret.len() > MAXIMUM_WEBHOOK_SECRET_BYTES {
        return Err(AiError::Forbidden);
    }
    let decoded_secret;
    let secret = if let Some(encoded) = exposed_secret.strip_prefix(b"whsec_") {
        decoded_secret = STANDARD.decode(encoded).map_err(|_| AiError::Forbidden)?;
        if decoded_secret.is_empty() || decoded_secret.len() > MAXIMUM_WEBHOOK_SECRET_BYTES {
            return Err(AiError::Forbidden);
        }
        decoded_secret.as_slice()
    } else {
        exposed_secret
    };

    let mut signed = Vec::with_capacity(
        headers
            .webhook_id
            .len()
            .saturating_add(headers.timestamp.len())
            .saturating_add(raw_body.len())
            .saturating_add(2),
    );
    signed.extend_from_slice(headers.webhook_id.as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(headers.timestamp.as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(raw_body);
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| AiError::Forbidden)?;
    mac.update(&signed);

    let mut signature_count = 0_usize;
    let mut verified = false;
    for candidate in headers.signature.split_ascii_whitespace() {
        signature_count = signature_count.saturating_add(1);
        if signature_count > MAXIMUM_SIGNATURES {
            return Err(AiError::Forbidden);
        }
        let encoded = candidate.strip_prefix("v1,").unwrap_or(candidate);
        verified |= STANDARD
            .decode(encoded)
            .ok()
            .is_some_and(|signature| mac.clone().verify_slice(&signature).is_ok());
    }
    if signature_count != 0 && verified {
        Ok(())
    } else {
        Err(AiError::Forbidden)
    }
}

pub(crate) fn webhook_receipt_identity(profile_id: &str, event_id: &str) -> (String, uuid::Uuid) {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/openai-webhook-receipt/v1\0");
    hasher.update(profile_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(event_id.as_bytes());
    let digest = hasher.finalize();
    let mut id_bytes = [0_u8; 16];
    id_bytes.copy_from_slice(&digest[..16]);
    (hex::encode(digest), uuid::Uuid::from_bytes(id_bytes))
}
