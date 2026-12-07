//! Protected provider-session cursor sealing, opening, and binding-hash verification.

use serde::{Deserialize, Serialize};
use sha2::Digest;
use uuid::Uuid;

use super::record::AiProviderSessionBindingRecord;
use super::service::OrmAiProviderSessionService;
use super::validation::{descriptor_from_record, record_scope_from_binding};
use crate::orm_sessions::map_protection;
use crate::orm_support::content_context;
use crate::{
    AiContentProtectionPolicy, AiError, AiProviderSessionCursor, AiProviderSessionDescriptor,
    AiScope, AiSessionId, ProtectedContentEnvelope,
};

const CURSOR_FORMAT_VERSION: u16 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ProtectedProviderSessionCursor {
    format_version: u16,
    cursor_kind: String,
    cursor: String,
    binding_hash: String,
}

impl OrmAiProviderSessionService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn protect_cursor(
        &self,
        binding_id: Uuid,
        session_id: AiSessionId,
        owner_principal_kind: &str,
        owner_subject: &str,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        descriptor: &AiProviderSessionDescriptor,
        cursor: AiProviderSessionCursor,
    ) -> Result<(serde_json::Value, String, String), AiError> {
        let cursor_fingerprint = cursor.fingerprint();
        let binding_hash = binding_hash(
            binding_id,
            session_id,
            owner_principal_kind,
            owner_subject,
            scope,
            descriptor,
            &cursor_fingerprint,
        )?;
        let (cursor_kind, cursor) = cursor.into_parts();
        let value = serde_json::to_value(ProtectedProviderSessionCursor {
            format_version: CURSOR_FORMAT_VERSION,
            cursor_kind: cursor_kind.clone(),
            cursor,
            binding_hash,
        })
        .map_err(|_| AiError::PersistenceFailed)?;
        let envelope = self
            .content_protector
            .protect(
                policy,
                &content_context(
                    "graphql_orm_ai_provider_session_bindings",
                    binding_id,
                    "protected_cursor",
                    scope,
                ),
                value,
            )
            .await
            .map_err(map_protection)?;
        let protected = serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)?;
        Ok((protected, cursor_kind, cursor_fingerprint))
    }

    pub(super) async fn open_cursor(
        &self,
        record: &AiProviderSessionBindingRecord,
        policy: &AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionCursor, AiError> {
        let scope = record_scope_from_binding(record);
        if policy.scope != scope || !policy.ready {
            return Err(AiError::RuntimeNotReady);
        }
        let protected = record
            .protected_cursor
            .as_ref()
            .ok_or(AiError::PersistenceFailed)?;
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(protected.clone()).map_err(|_| AiError::PersistenceFailed)?;
        let value = self
            .content_protector
            .open(
                policy,
                &content_context(
                    "graphql_orm_ai_provider_session_bindings",
                    record.id,
                    "protected_cursor",
                    &scope,
                ),
                &envelope,
            )
            .await
            .map_err(map_protection)?;
        let payload: ProtectedProviderSessionCursor =
            serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        let descriptor = descriptor_from_record(record)?;
        let expected_hash = binding_hash(
            record.id,
            AiSessionId(record.session_id),
            &record.owner_principal_kind,
            &record.owner_subject,
            &scope,
            &descriptor,
            &record.cursor_fingerprint,
        )?;
        if payload.format_version != CURSOR_FORMAT_VERSION
            || payload.cursor_kind != record.cursor_kind
            || payload.binding_hash != expected_hash
        {
            return Err(AiError::PersistenceFailed);
        }
        let cursor = AiProviderSessionCursor::new(payload.cursor_kind, payload.cursor)?;
        if cursor.fingerprint() != record.cursor_fingerprint {
            return Err(AiError::PersistenceFailed);
        }
        Ok(cursor)
    }
}

pub(super) fn binding_hash(
    binding_id: Uuid,
    session_id: AiSessionId,
    owner_principal_kind: &str,
    owner_subject: &str,
    scope: &AiScope,
    descriptor: &AiProviderSessionDescriptor,
    cursor_fingerprint: &str,
) -> Result<String, AiError> {
    let value = serde_json::json!({
        "format": "graphql-orm-ai/provider-session-binding/v1",
        "bindingId": binding_id,
        "sessionId": session_id.0,
        "ownerPrincipalKind": owner_principal_kind,
        "ownerSubject": owner_subject,
        "scope": scope,
        "descriptor": descriptor,
        "cursorFingerprint": cursor_fingerprint,
    });
    let bytes = serde_json::to_vec(&value).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(sha2::Sha256::digest(bytes)))
}
