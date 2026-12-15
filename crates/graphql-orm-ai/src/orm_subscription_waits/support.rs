//! Persisted-state checks and source errors shared by durable waits.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use time::OffsetDateTime;

use crate::persistence::{
    AiRunStepRecordWhereInput, AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordWhereInput,
    AiToolCallRecordWhereInput,
};
use crate::{AiError, ModelContinuation};

use super::protected::ProtectedProviderResult;
use super::types::AiSubscriptionWaitClaim;

const MAXIMUM_SAFE_FINGERPRINT_BYTES: usize = 64;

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
        // Says nothing about the wait: a later attempt asks again.
        crate::AiSubscriptionSourceError::Unavailable => AiError::PersistenceFailed,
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
