//! Budget counter record decoding and mutation input builders.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::amounts::{amount_from_i64, amount_to_i64, stored_amounts};
use super::periods::BudgetPeriod;
use crate::persistence::{
    AiBudgetCounterRecord, CreateAiBudgetCounterRecordInput, UpdateAiBudgetCounterRecordInput,
};
use crate::{AiBudgetAmounts, AiError};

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
