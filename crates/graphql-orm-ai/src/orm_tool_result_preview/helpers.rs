//! Pure helpers for tool-result preview envelopes, JSON bounds, and classification labels.

use crate::{AiError, ContentProtectionContext, DataClassification};

pub(super) fn protection_context(
    row_id: uuid::Uuid,
    field: &str,
    scope: &crate::AiScope,
) -> ContentProtectionContext {
    ContentProtectionContext {
        entity: "graphql_orm_ai_tool_calls".to_owned(),
        row_id: row_id.to_string(),
        field: field.to_owned(),
        scope: scope.clone(),
    }
}

pub(super) fn extract_exact_result(
    value: &serde_json::Value,
) -> Result<&serde_json::Value, AiError> {
    let object = value.as_object().ok_or(AiError::PersistenceFailed)?;
    if object.len() != 2
        || !object.contains_key("data")
        || !object
            .get("errorCodes")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|codes| {
                codes.len() <= 32
                    && codes.iter().all(|code| {
                        code.as_str().is_some_and(|code| {
                            !code.is_empty()
                                && code.len() <= 100
                                && code.bytes().all(|byte| {
                                    byte.is_ascii_uppercase()
                                        || byte.is_ascii_digit()
                                        || byte == b'_'
                                })
                        })
                    })
            })
    {
        return Err(AiError::PersistenceFailed);
    }
    object.get("data").ok_or(AiError::PersistenceFailed)
}

pub(super) fn application_tool_failure_code(
    value: &str,
) -> Option<crate::AiApplicationToolFailureCode> {
    use crate::AiApplicationToolFailureCode as Code;

    if let Some(reason) = crate::ToolPreExecutionRejectionReason::from_failure_code(value) {
        return Some(Code::NotStarted(reason));
    }

    let code = match value {
        "invalid_arguments" => Code::InvalidArguments,
        "selection_too_large" => Code::SelectionTooLarge,
        "relationship_depth_exceeded" => Code::RelationshipDepthExceeded,
        "result_budget_exceeded" => Code::ResultBudgetExceeded,
        "tool_call_limit_reached" => Code::ToolCallLimitReached,
        "capability_stale" => Code::CapabilityStale,
        "selection_stale" => Code::SelectionStale,
        "authorization_denied" => Code::AuthorizationDenied,
        "preflight_authentication_required" => Code::AuthenticationRequired,
        "preflight_authorization_denied" => Code::PreflightAuthorizationDenied,
        "temporarily_unavailable" => Code::TemporarilyUnavailable,
        "tool_unavailable" => Code::ToolUnavailable,
        "resolver_validation_failed" => Code::ResolverValidationFailed,
        "resolver_execution_failed" => Code::ResolverExecutionFailed,
        "not_found" => Code::NotFound,
        _ => return None,
    };
    Some(exhaustive_browser_failure_code(code))
}

const fn exhaustive_browser_failure_code(
    code: crate::AiApplicationToolFailureCode,
) -> crate::AiApplicationToolFailureCode {
    use crate::AiApplicationToolFailureCode as Code;

    match code {
        Code::NotStarted(_) => code,
        Code::InvalidArguments
        | Code::SelectionTooLarge
        | Code::RelationshipDepthExceeded
        | Code::ResultBudgetExceeded
        | Code::ToolCallLimitReached
        | Code::CapabilityStale
        | Code::SelectionStale
        | Code::AuthorizationDenied
        | Code::AuthenticationRequired
        | Code::PreflightAuthorizationDenied
        | Code::TemporarilyUnavailable
        | Code::ToolUnavailable
        | Code::ResolverValidationFailed
        | Code::ResolverExecutionFailed
        | Code::NotFound => code,
    }
}

pub(super) fn extract_safe_failure(
    value: &serde_json::Value,
    code: crate::AiApplicationToolFailureCode,
) -> Result<serde_json::Value, AiError> {
    let object = value.as_object().ok_or(AiError::PersistenceFailed)?;
    if object.len() != 4
        || object.get("version").and_then(serde_json::Value::as_u64)
            != Some(u64::from(crate::AI_APPLICATION_TOOL_FAILURE_VERSION))
        || object.get("ok").and_then(serde_json::Value::as_bool) != Some(false)
        || object.get("code").and_then(serde_json::Value::as_str) != Some(code.as_str())
        || object.get("retryable").and_then(serde_json::Value::as_bool) != Some(code.retryable())
    {
        return Err(AiError::PersistenceFailed);
    }
    Ok(value.clone())
}

pub(super) fn json_shape(value: &serde_json::Value, depth: usize) -> Result<(usize, u64), AiError> {
    if depth > 64 {
        return Err(AiError::Forbidden);
    }
    match value {
        serde_json::Value::Array(values) => {
            let mut maximum_depth = depth;
            let mut records = u64::try_from(values.len()).map_err(|_| AiError::Forbidden)?;
            for value in values {
                let (child_depth, child_records) = json_shape(value, depth + 1)?;
                maximum_depth = maximum_depth.max(child_depth);
                records = records
                    .checked_add(child_records)
                    .ok_or(AiError::Forbidden)?;
            }
            Ok((maximum_depth, records))
        }
        serde_json::Value::Object(values) => {
            let mut maximum_depth = depth;
            let mut records = 0u64;
            for value in values.values() {
                let (child_depth, child_records) = json_shape(value, depth + 1)?;
                maximum_depth = maximum_depth.max(child_depth);
                records = records
                    .checked_add(child_records)
                    .ok_or(AiError::Forbidden)?;
            }
            Ok((maximum_depth, records))
        }
        _ => Ok((depth, 0)),
    }
}

pub(super) fn parse_classification(value: &str) -> Result<DataClassification, AiError> {
    match value {
        "public" => Ok(DataClassification::Public),
        "internal" => Ok(DataClassification::Internal),
        "confidential" => Ok(DataClassification::Confidential),
        "restricted" => Ok(DataClassification::Restricted),
        "secret" => Ok(DataClassification::Secret),
        _ => Err(AiError::PersistenceFailed),
    }
}

pub(super) const fn classification_name(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}
