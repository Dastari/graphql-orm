use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

use super::types::AiSubscriptionWaitClaim;
use crate::persistence::{
    AiRunStepRecordWhereInput, AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordWhereInput,
    AiToolCallRecordWhereInput,
};
use crate::{
    AiDisclosureSchema, AiEgressManifest, AiError, AiGraphqlSubscriptionCondition, AiRuleRunUsage,
    AiScope, AiSubscriptionWaiterId, AiToolDescriptor, ModelContinuation,
};

pub(super) const MAXIMUM_SAFE_FINGERPRINT_BYTES: usize = 64;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedWaitRequest {
    pub(super) format_version: u32,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: AiDisclosureSchema,
    pub(super) variables: Value,
    pub(super) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: Value,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) provider_result: Value,
    pub(super) pending_continuation: ModelContinuation,
    pub(super) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(super) source_id: String,
    pub(super) source_registration_fingerprint: String,
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedProviderResult {
    pub(super) format_version: u32,
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: crate::ProviderKind,
    pub(super) provider_model: String,
    #[serde(default)]
    pub(super) reasoning_effort: crate::ModelReasoningEffort,
    pub(super) events: Vec<crate::ProviderEvent>,
    pub(super) usage: crate::AiBudgetAmounts,
    pub(super) cached_input_tokens: u64,
    pub(super) builtin_usage: crate::AiProviderBuiltinUsage,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: Uuid,
    pub(super) previous_response_id: Option<String>,
    pub(super) tool_calls: Vec<ProtectedProviderToolCall>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedProviderToolCall {
    pub(super) call_id: String,
    pub(super) tool_id: String,
    pub(super) provider_name: String,
    pub(super) tool_fingerprint: String,
    pub(super) arguments: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedWaitOutcome {
    pub(super) format_version: u32,
    pub(super) waiter_id: AiSubscriptionWaiterId,
    pub(super) outcome_kind: String,
    pub(super) source_event_fingerprint: Option<String>,
    pub(super) source_event: Option<Value>,
    pub(super) output: Value,
    pub(super) egress_manifest: AiEgressManifest,
    pub(super) egress_decision_id: crate::AiEgressDecisionId,
    pub(super) pending_continuation: ModelContinuation,
    pub(super) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(super) provider_call_id: String,
    pub(super) tool_id: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
}

pub(super) fn enforce_size(value: &serde_json::Value, maximum: usize) -> Result<(), AiError> {
    if serde_json::to_vec(value)
        .map_err(|_| AiError::PersistenceFailed)?
        .len()
        > maximum
    {
        return Err(AiError::InvalidInput(
            "subscription wait protected state exceeds deployment limit".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_claimed_waiter(
    waiter: &AiSubscriptionWaiterRecord,
    claim: &AiSubscriptionWaitClaim,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if waiter.id != claim.waiter_id.0
        || waiter.run_id != claim.run_id.0
        || waiter.state != "claimed"
        || waiter.claim_owner.as_deref() != Some(claim.worker_id.as_str())
        || waiter.claim_generation != claim.claim_generation
        || waiter.claim_expires_at != Some(claim.claim_expires_at.unix_timestamp())
        || waiter
            .claim_expires_at
            .is_none_or(|expires| expires <= now.unix_timestamp())
        || waiter.row_version != claim.row_version
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn waiter_exact_state(state: &str) -> AiSubscriptionWaiterRecordWhereInput {
    AiSubscriptionWaiterRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(super) fn tool_call_exact_state(state: &str) -> AiToolCallRecordWhereInput {
    AiToolCallRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(super) fn run_step_row_version_only() -> AiRunStepRecordWhereInput {
    AiRunStepRecordWhereInput::default()
}

pub(super) fn condition_matches(
    root_field: &str,
    condition: Option<&AiGraphqlSubscriptionCondition>,
    data: &Value,
) -> Result<bool, AiError> {
    let Some(condition) = condition else {
        return Ok(true);
    };
    let root = data
        .as_object()
        .and_then(|object| object.get(root_field))
        .and_then(Value::as_object)
        .ok_or(AiError::ToolExecutionFailed)?;
    let actual = root
        .get(&condition.field)
        .ok_or(AiError::ToolExecutionFailed)?;
    let operator = serde_json::to_value(condition.operator)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(AiError::ToolExecutionFailed)?;
    match operator.as_str() {
        "equal" => Ok(actual == &condition.value),
        "not_equal" => Ok(actual != &condition.value),
        "less_than" => ordered_json(actual, &condition.value).map(|order| order.is_lt()),
        "less_than_or_equal" => ordered_json(actual, &condition.value).map(|order| !order.is_gt()),
        "greater_than" => ordered_json(actual, &condition.value).map(|order| order.is_gt()),
        "greater_than_or_equal" => {
            ordered_json(actual, &condition.value).map(|order| !order.is_lt())
        }
        _ => Err(AiError::ToolExecutionFailed),
    }
}

pub(super) fn ordered_json(left: &Value, right: &Value) -> Result<std::cmp::Ordering, AiError> {
    match (left, right) {
        (Value::String(left), Value::String(right)) => Ok(left.cmp(right)),
        (Value::Number(left), Value::Number(right)) => {
            let left = exact_json_decimal(left)?;
            let right = exact_json_decimal(right)?;
            Ok(left.cmp(&right))
        }
        _ => Err(AiError::ToolExecutionFailed),
    }
}

pub(super) fn exact_json_decimal(number: &serde_json::Number) -> Result<Decimal, AiError> {
    let value = number.to_string();
    value
        .parse::<Decimal>()
        .or_else(|_| Decimal::from_scientific(&value))
        .map_err(|_| AiError::ToolExecutionFailed)
}

pub(super) fn valid_fingerprint(value: &str) -> bool {
    value.len() == MAXIMUM_SAFE_FINGERPRINT_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(super) fn map_source(error: crate::AiSubscriptionSourceError) -> AiError {
    match error {
        crate::AiSubscriptionSourceError::Authorization => AiError::Forbidden,
        crate::AiSubscriptionSourceError::ResetRequired => AiError::ToolExecutionFailed,
        crate::AiSubscriptionSourceError::InvalidPosition
        | crate::AiSubscriptionSourceError::InvalidEvent
        | crate::AiSubscriptionSourceError::LimitExceeded => {
            AiError::InvalidInput("subscription source returned invalid bounded state".to_owned())
        }
        crate::AiSubscriptionSourceError::Unavailable => AiError::ToolExecutionFailed,
    }
}

pub(super) fn source_state_is_invalid(error: &crate::AiSubscriptionSourceError) -> bool {
    matches!(
        error,
        crate::AiSubscriptionSourceError::InvalidPosition
            | crate::AiSubscriptionSourceError::InvalidEvent
            | crate::AiSubscriptionSourceError::LimitExceeded
    )
}

pub(super) fn valid_provider_snapshot(
    provider: &ProtectedProviderResult,
    continuation: &ModelContinuation,
) -> bool {
    if provider.events.is_empty()
        || provider.events.len() > 16_384
        || provider.usage.runs != 1
        || provider.cached_input_tokens > provider.usage.input_tokens
        || provider.builtin_usage.total_calls() > provider.usage.tool_units
        || provider
            .previous_response_id
            .as_ref()
            .is_some_and(|reference| reference.is_empty() || reference.len() > 1_024)
    {
        return false;
    }
    match continuation {
        ModelContinuation::ProviderResponse { response_id } => {
            provider.provider_response_id.as_deref() == Some(response_id)
        }
        ModelContinuation::StatelessConversation { .. } => provider.provider_response_id.is_none(),
    }
}
