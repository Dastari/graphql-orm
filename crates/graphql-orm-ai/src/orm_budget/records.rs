use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use time::OffsetDateTime;
use uuid::Uuid;

use super::types::BudgetPeriod;
use crate::persistence::{
    AiBudgetCounterRecord, AiBudgetReservationRecord, CreateAiBudgetCounterRecordInput,
    UpdateAiBudgetCounterRecordInput,
};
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

pub(super) fn counter_reserved(record: &AiBudgetCounterRecord) -> Result<AiBudgetAmounts, AiError> {
    stored_amounts(AiBudgetAmounts {
        input_tokens: amount_from_i64(record.reserved_input_tokens)?,
        output_tokens: amount_from_i64(record.reserved_output_tokens)?,
        tool_units: amount_from_i64(record.reserved_tool_units)?,
        image_units: amount_from_i64(record.reserved_image_units)?,
        cost_microunits: amount_from_i64(record.reserved_cost_microunits)?,
        runs: amount_from_i64(record.reserved_runs)?,
    })
}

pub(super) fn counter_committed(
    record: &AiBudgetCounterRecord,
) -> Result<AiBudgetAmounts, AiError> {
    stored_amounts(AiBudgetAmounts {
        input_tokens: amount_from_i64(record.committed_input_tokens)?,
        output_tokens: amount_from_i64(record.committed_output_tokens)?,
        tool_units: amount_from_i64(record.committed_tool_units)?,
        image_units: amount_from_i64(record.committed_image_units)?,
        cost_microunits: amount_from_i64(record.committed_cost_microunits)?,
        runs: amount_from_i64(record.committed_runs)?,
    })
}

pub(super) fn stored_amounts(amounts: AiBudgetAmounts) -> Result<AiBudgetAmounts, AiError> {
    ensure_storable(amounts.input_tokens)?;
    ensure_storable(amounts.output_tokens)?;
    ensure_storable(amounts.tool_units)?;
    ensure_storable(amounts.image_units)?;
    ensure_storable(amounts.cost_microunits)?;
    ensure_storable(amounts.runs)?;
    Ok(amounts)
}

pub(super) fn checked_add(
    left: AiBudgetAmounts,
    right: AiBudgetAmounts,
) -> Result<AiBudgetAmounts, AiError> {
    stored_amounts(AiBudgetAmounts {
        input_tokens: checked_component_add(left.input_tokens, right.input_tokens)?,
        output_tokens: checked_component_add(left.output_tokens, right.output_tokens)?,
        tool_units: checked_component_add(left.tool_units, right.tool_units)?,
        image_units: checked_component_add(left.image_units, right.image_units)?,
        cost_microunits: checked_component_add(left.cost_microunits, right.cost_microunits)?,
        runs: checked_component_add(left.runs, right.runs)?,
    })
}

pub(super) fn checked_sub(
    left: AiBudgetAmounts,
    right: AiBudgetAmounts,
) -> Result<AiBudgetAmounts, AiError> {
    Ok(AiBudgetAmounts {
        input_tokens: checked_component_sub(left.input_tokens, right.input_tokens)?,
        output_tokens: checked_component_sub(left.output_tokens, right.output_tokens)?,
        tool_units: checked_component_sub(left.tool_units, right.tool_units)?,
        image_units: checked_component_sub(left.image_units, right.image_units)?,
        cost_microunits: checked_component_sub(left.cost_microunits, right.cost_microunits)?,
        runs: checked_component_sub(left.runs, right.runs)?,
    })
}

fn saturating_sub(left: AiBudgetAmounts, right: AiBudgetAmounts) -> AiBudgetAmounts {
    AiBudgetAmounts {
        input_tokens: left.input_tokens.saturating_sub(right.input_tokens),
        output_tokens: left.output_tokens.saturating_sub(right.output_tokens),
        tool_units: left.tool_units.saturating_sub(right.tool_units),
        image_units: left.image_units.saturating_sub(right.image_units),
        cost_microunits: left.cost_microunits.saturating_sub(right.cost_microunits),
        runs: left.runs.saturating_sub(right.runs),
    }
}

fn checked_component_add(left: u64, right: u64) -> Result<u64, AiError> {
    left.checked_add(right)
        .ok_or_else(|| AiError::InvalidConfiguration("AI budget amount overflow".to_owned()))
}

fn checked_component_sub(left: u64, right: u64) -> Result<u64, AiError> {
    left.checked_sub(right).ok_or(AiError::PersistenceFailed)
}

fn ensure_storable(value: u64) -> Result<(), AiError> {
    i64::try_from(value)
        .map(|_| ())
        .map_err(|_| AiError::InvalidConfiguration("AI budget amount exceeds storage".to_owned()))
}

fn amount_from_i64(value: i64) -> Result<u64, AiError> {
    u64::try_from(value).map_err(|_| AiError::PersistenceFailed)
}

pub(super) fn amount_to_i64(value: u64) -> Result<i64, OrmPublicError> {
    i64::try_from(value).map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))
}

pub(super) fn counter_create(
    policy_id: Uuid,
    policy_version: i64,
    period: &BudgetPeriod,
    reserved: AiBudgetAmounts,
) -> Result<CreateAiBudgetCounterRecordInput, OrmPublicError> {
    Ok(CreateAiBudgetCounterRecordInput {
        budget_policy_id: policy_id,
        policy_version,
        period_key: period.key.clone(),
        period_started_at: period.started_at,
        period_ends_at: period.ends_at,
        reserved_input_tokens: amount_to_i64(reserved.input_tokens)?,
        reserved_output_tokens: amount_to_i64(reserved.output_tokens)?,
        reserved_tool_units: amount_to_i64(reserved.tool_units)?,
        reserved_image_units: amount_to_i64(reserved.image_units)?,
        reserved_cost_microunits: amount_to_i64(reserved.cost_microunits)?,
        reserved_runs: amount_to_i64(reserved.runs)?,
        committed_input_tokens: 0,
        committed_output_tokens: 0,
        committed_tool_units: 0,
        committed_image_units: 0,
        committed_cost_microunits: 0,
        committed_runs: 0,
    })
}

pub(super) fn counter_update(
    policy_version: i64,
    period: &BudgetPeriod,
    reserved: AiBudgetAmounts,
    committed: AiBudgetAmounts,
) -> Result<UpdateAiBudgetCounterRecordInput, OrmPublicError> {
    let mut update = counter_amount_update(reserved, committed)?;
    update.policy_version = Some(policy_version);
    update.period_started_at = Some(period.started_at);
    update.period_ends_at = Some(period.ends_at);
    Ok(update)
}

pub(super) fn counter_amount_update(
    reserved: AiBudgetAmounts,
    committed: AiBudgetAmounts,
) -> Result<UpdateAiBudgetCounterRecordInput, OrmPublicError> {
    Ok(UpdateAiBudgetCounterRecordInput {
        reserved_input_tokens: Some(amount_to_i64(reserved.input_tokens)?),
        reserved_output_tokens: Some(amount_to_i64(reserved.output_tokens)?),
        reserved_tool_units: Some(amount_to_i64(reserved.tool_units)?),
        reserved_image_units: Some(amount_to_i64(reserved.image_units)?),
        reserved_cost_microunits: Some(amount_to_i64(reserved.cost_microunits)?),
        reserved_runs: Some(amount_to_i64(reserved.runs)?),
        committed_input_tokens: Some(amount_to_i64(committed.input_tokens)?),
        committed_output_tokens: Some(amount_to_i64(committed.output_tokens)?),
        committed_tool_units: Some(amount_to_i64(committed.tool_units)?),
        committed_image_units: Some(amount_to_i64(committed.image_units)?),
        committed_cost_microunits: Some(amount_to_i64(committed.cost_microunits)?),
        committed_runs: Some(amount_to_i64(committed.runs)?),
        ..Default::default()
    })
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
