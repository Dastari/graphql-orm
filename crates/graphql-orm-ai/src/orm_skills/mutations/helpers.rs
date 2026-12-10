//! Shared audit, serialization, and existence-hiding helpers for skill mutations.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use serde::Serialize;
use uuid::Uuid;

use crate::AiError;
use crate::AiOrmBackend;
use crate::persistence::{AiAuditEventRecord, CreateAiAuditEventRecordInput};

pub(super) async fn insert_skill_audit(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    actor: &str,
    action: &str,
    skill_id: Uuid,
    reason_code: &str,
) -> Result<(), OrmPublicError> {
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "user".to_owned(),
        actor_subject: actor.to_owned(),
        action: action.to_owned(),
        resource_kind: "ai_skill".to_owned(),
        resource_reference: skill_id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id: Uuid::new_v4().to_string(),
        causation_id: None,
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

pub(super) fn to_json<T: Serialize>(value: &T) -> Result<serde_json::Value, OrmPublicError> {
    serde_json::to_value(value).map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

pub(super) fn hide_inaccessible_id(error: AiError) -> AiError {
    match error {
        AiError::Forbidden => AiError::NotFound,
        other => other,
    }
}
