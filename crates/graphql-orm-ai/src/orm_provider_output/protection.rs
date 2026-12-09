//! Content-protection context construction and envelope serialization helpers.

use uuid::Uuid;

use crate::{AiContentProtector, AiError, AiScope, ContentProtectionContext};

pub(super) async fn protect_value(
    protector: &dyn AiContentProtector,
    policy: &crate::AiContentProtectionPolicy,
    context: ContentProtectionContext,
    value: serde_json::Value,
) -> Result<serde_json::Value, AiError> {
    let envelope =
        protector
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
    serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
}

pub(super) fn context(
    entity: &str,
    row_id: Uuid,
    field: &str,
    scope: &AiScope,
) -> ContentProtectionContext {
    ContentProtectionContext {
        entity: entity.to_owned(),
        row_id: row_id.to_string(),
        field: field.to_owned(),
        scope: scope.clone(),
    }
}
