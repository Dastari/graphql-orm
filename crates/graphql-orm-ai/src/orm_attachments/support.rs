use agql_auth::AuthPrincipal;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::orm_support::principal_identity;
use crate::persistence::{AiAttachmentRecord, AiSessionRecord};
use crate::{AiAttachmentView, AiError, AiScope, valid_safe_reference};

pub(super) fn is_session_owner(principal: &AuthPrincipal, session: &AiSessionRecord) -> bool {
    let (kind, subject) = principal_identity(principal);
    session.owner_principal_kind == kind && session.owner_subject == subject
}

pub(super) fn is_attachment_owner(
    principal: &AuthPrincipal,
    attachment: &AiAttachmentRecord,
) -> bool {
    let (kind, subject) = principal_identity(principal);
    attachment.owner_principal_kind == kind && attachment.owner_subject == subject
}

pub(super) fn session_scope(session: &AiSessionRecord) -> AiScope {
    AiScope {
        kind: session.scope_kind.clone(),
        id: session.scope_id.clone(),
        tenant_id: session.tenant_id.clone(),
    }
}

pub(super) fn attachment_view(record: &AiAttachmentRecord) -> AiAttachmentView {
    AiAttachmentView {
        id: record.id,
        session_id: record.session_id,
        message_id: record.message_id,
        safe_filename: record.safe_filename.clone(),
        declared_mime: record.declared_mime.clone(),
        detected_mime: record.detected_mime.clone(),
        expected_byte_count: record.expected_byte_count,
        byte_count: record.byte_count,
        quarantine_state: record.quarantine_state.clone(),
        scan_state: record.scan_state.clone(),
        rejection_code: record.rejection_code.clone(),
        created_at: record.created_at,
        finalized_at: record.finalized_at,
    }
}

pub(super) fn sanitize_filename(value: &str, maximum_bytes: usize) -> Result<String, AiError> {
    let basename = value.rsplit(['/', '\\']).next().unwrap_or_default().trim();
    if basename.is_empty() || basename == "." || basename == ".." {
        return Err(AiError::InvalidInput(
            "invalid attachment filename".to_owned(),
        ));
    }
    let mut safe = String::new();
    for character in basename.chars() {
        let character = if character.is_control() || matches!(character, '/' | '\\' | ':') {
            '_'
        } else {
            character
        };
        if safe.len().saturating_add(character.len_utf8()) > maximum_bytes {
            break;
        }
        safe.push(character);
    }
    let safe = safe.trim_matches([' ', '.']).to_owned();
    if safe.is_empty() {
        return Err(AiError::InvalidInput(
            "invalid attachment filename".to_owned(),
        ));
    }
    Ok(safe)
}

pub(super) fn token_hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub(super) fn constant_time_hash_eq(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

pub(super) fn scope_hash(scope: &AiScope) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/attachment-scope/v1\0");
    hash.update(scope.kind.as_bytes());
    hash.update(b"\0");
    hash.update(scope.id.as_bytes());
    hash.update(b"\0");
    if let Some(tenant_id) = &scope.tenant_id {
        hash.update(tenant_id.as_bytes());
    }
    hex::encode(hash.finalize())
}

pub(super) fn safe_reason(value: &str) -> String {
    if valid_safe_reference(value, 128) {
        value.to_owned()
    } else {
        "attachment_rejected".to_owned()
    }
}

pub(crate) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    crate::content_protection::map_orm_protection_error("attachment", error)
}
