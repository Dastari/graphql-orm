use std::collections::BTreeMap;

use agql_auth::PrincipalReferenceKind;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::AiSessionRecord;
use crate::{AiError, AiProviderCallResult, AiRunLease, AiScope, AiUiIntentTypeBinding};

pub(super) fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = match &lease.principal_reference().kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if session.id != lease.session_id().0
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_kind
        || session.owner_subject != lease.principal_reference().subject
        || session.scope_kind != scope.kind
        || session.scope_id != scope.id
        || session.tenant_id != scope.tenant_id
        || lease
            .principal_reference()
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| scope.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn source_hash(
    lease: &AiRunLease,
    result: &AiProviderCallResult,
    binding: &AiUiIntentTypeBinding,
    payload: &serde_json::Value,
) -> Result<[u8; 32], AiError> {
    let value = json!({
        "format": "graphql-orm-ai-ui-intent-source-v1",
        "session_id": lease.session_id().0,
        "run_id": lease.run_id().0,
        "attempt_id": lease.attempt_id(),
        "lease_generation": lease.lease_generation(),
        "provider_kind": result.provider_kind().as_str(),
        "provider_model": result.provider_model(),
        "provider_response_id": result.provider_response_id(),
        "budget_reservation_id": result.budget_reservation_id().0,
        "intent_type": binding.intent_type.as_str(),
        "descriptor_fingerprint": binding.descriptor_fingerprint,
        "payload": payload,
    });
    let bytes =
        serde_json::to_vec(&canonical_json(&value)).map_err(|_| AiError::PersistenceFailed)?;
    Ok(Sha256::digest(bytes).into())
}

pub(super) fn derived_uuid(domain: &[u8], source_hash: &[u8; 32]) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(source_hash);
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(canonical_json).collect())
        }
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        value => value.clone(),
    }
}
