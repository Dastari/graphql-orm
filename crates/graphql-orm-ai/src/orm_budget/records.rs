//! Persisted budget reservation record decoding and enum parsing.

use std::collections::BTreeSet;

use time::OffsetDateTime;
use uuid::Uuid;

use super::amounts::{amount_from_i64, saturating_sub, stored_amounts};
use crate::persistence::AiBudgetReservationRecord;
use crate::{
    AiBudgetAmounts, AiBudgetReconciliationResult, AiBudgetReservation, AiBudgetReservationId,
    AiBudgetReservationState, AiError, AiRunId, ModelReasoningEffort, ProviderKind,
};

pub(super) fn record_to_reservation(
    record: &AiBudgetReservationRecord,
) -> Result<AiBudgetReservation, AiError> {
    AiBudgetReservation::from_persisted(
        AiBudgetReservationId(record.id),
        AiRunId(record.run_id),
        record.attempt_id,
        record.lease_generation,
        parse_provider_kind(&record.provider_kind)?,
        record.provider_model.clone(),
        parse_reasoning_effort(&record.reasoning_effort)?,
        record.pricing_policy_version.clone(),
        reservation_amounts(record)?,
        reservation_actual(record)?,
        parse_reservation_state(&record.state)?,
        OffsetDateTime::from_unix_timestamp(record.expires_at)
            .map_err(|_| AiError::PersistenceFailed)?,
    )
}

fn parse_reasoning_effort(value: &str) -> Result<ModelReasoningEffort, AiError> {
    match value {
        "unspecified" => Ok(ModelReasoningEffort::Unspecified),
        "none" => Ok(ModelReasoningEffort::None),
        "low" => Ok(ModelReasoningEffort::Low),
        "medium" => Ok(ModelReasoningEffort::Medium),
        "high" => Ok(ModelReasoningEffort::High),
        "xhigh" => Ok(ModelReasoningEffort::XHigh),
        "max" => Ok(ModelReasoningEffort::Max),
        "ultra" => Ok(ModelReasoningEffort::Ultra),
        _ => Err(AiError::PersistenceFailed),
    }
}

pub(super) fn record_to_reconciliation_result(
    record: &AiBudgetReservationRecord,
) -> Result<AiBudgetReconciliationResult, AiError> {
    let reservation = record_to_reservation(record)?;
    let reserved = reservation.reserved();
    let actual = reservation.actual();
    let (committed, released, held) = match reservation.state() {
        AiBudgetReservationState::Committed => {
            let actual = actual.ok_or(AiError::PersistenceFailed)?;
            (
                actual,
                saturating_sub(reserved, actual),
                AiBudgetAmounts::default(),
            )
        }
        AiBudgetReservationState::Released | AiBudgetReservationState::Expired => (
            AiBudgetAmounts::default(),
            reserved,
            AiBudgetAmounts::default(),
        ),
        AiBudgetReservationState::Uncertain => (
            AiBudgetAmounts::default(),
            AiBudgetAmounts::default(),
            reserved,
        ),
        AiBudgetReservationState::Reserved => (
            AiBudgetAmounts::default(),
            AiBudgetAmounts::default(),
            reserved,
        ),
    };
    Ok(AiBudgetReconciliationResult {
        reservation,
        committed,
        released,
        held,
    })
}

pub(super) fn reservation_counter_ids(
    record: &AiBudgetReservationRecord,
) -> Result<Vec<Uuid>, AiError> {
    let ids: Vec<Uuid> = serde_json::from_value(record.budget_counter_ids.clone())
        .map_err(|_| AiError::PersistenceFailed)?;
    let unique = ids.iter().copied().collect::<BTreeSet<_>>();
    if ids.is_empty() || unique.len() != ids.len() {
        return Err(AiError::PersistenceFailed);
    }
    Ok(ids)
}

pub(super) fn reservation_amounts(
    record: &AiBudgetReservationRecord,
) -> Result<AiBudgetAmounts, AiError> {
    stored_amounts(AiBudgetAmounts {
        input_tokens: amount_from_i64(record.reserved_input_tokens)?,
        output_tokens: amount_from_i64(record.reserved_output_tokens)?,
        tool_units: amount_from_i64(record.reserved_tool_units)?,
        image_units: amount_from_i64(record.reserved_image_units)?,
        cost_microunits: amount_from_i64(record.reserved_cost_microunits)?,
        runs: amount_from_i64(record.reserved_runs)?,
    })
}

pub(super) fn reservation_actual(
    record: &AiBudgetReservationRecord,
) -> Result<Option<AiBudgetAmounts>, AiError> {
    let values = [
        record.actual_input_tokens,
        record.actual_output_tokens,
        record.actual_tool_units,
        record.actual_image_units,
        record.actual_cost_microunits,
        record.actual_runs,
    ];
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    if values.iter().any(Option::is_none) {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(stored_amounts(AiBudgetAmounts {
        input_tokens: amount_from_i64(
            record
                .actual_input_tokens
                .ok_or(AiError::PersistenceFailed)?,
        )?,
        output_tokens: amount_from_i64(
            record
                .actual_output_tokens
                .ok_or(AiError::PersistenceFailed)?,
        )?,
        tool_units: amount_from_i64(record.actual_tool_units.ok_or(AiError::PersistenceFailed)?)?,
        image_units: amount_from_i64(
            record
                .actual_image_units
                .ok_or(AiError::PersistenceFailed)?,
        )?,
        cost_microunits: amount_from_i64(
            record
                .actual_cost_microunits
                .ok_or(AiError::PersistenceFailed)?,
        )?,
        runs: amount_from_i64(record.actual_runs.ok_or(AiError::PersistenceFailed)?)?,
    })?))
}

fn parse_provider_kind(value: &str) -> Result<ProviderKind, AiError> {
    match value {
        "openai" => Ok(ProviderKind::OpenAi),
        "anthropic" => Ok(ProviderKind::Anthropic),
        "xai" => Ok(ProviderKind::Xai),
        "ollama" => Ok(ProviderKind::Ollama),
        "openai_compatible" => Ok(ProviderKind::OpenAiCompatible),
        "local_harness" => Ok(ProviderKind::LocalHarness),
        "chat_completions" => Ok(ProviderKind::ChatCompletions),
        _ => Err(AiError::PersistenceFailed),
    }
}

pub(super) fn parse_reservation_state(value: &str) -> Result<AiBudgetReservationState, AiError> {
    AiBudgetReservationState::from_persisted(value).ok_or(AiError::PersistenceFailed)
}
