use serde::Deserialize;

use crate::persistence::AiSkillRecord;
use crate::{AiError, AiScope, ContentProtectionError};

pub(super) fn skill_scope(skill: &AiSkillRecord) -> AiScope {
    AiScope {
        kind: skill.scope_kind.clone(),
        id: skill.scope_id.clone(),
        tenant_id: skill.tenant_id.clone(),
    }
}

pub(super) fn from_value<T: for<'de> Deserialize<'de>>(
    value: serde_json::Value,
    field: &str,
) -> Result<T, AiError> {
    serde_json::from_value(value)
        .map_err(|_| AiError::InvalidConfiguration(format!("invalid stored skill {field}")))
}

pub(super) fn map_protection(error: ContentProtectionError) -> AiError {
    let code = match error {
        ContentProtectionError::PolicyNotReady => return AiError::RuntimeNotReady,
        ContentProtectionError::KeyUnavailable => "key_unavailable",
        ContentProtectionError::ValidationFailed => "validation_failed",
        ContentProtectionError::Unsupported => "unsupported",
    };
    tracing::debug!(target: "graphql_orm_ai::orm_skills", code, "AI skill content protection failed");
    AiError::PersistenceFailed
}
