//! Checked budget-amount arithmetic and storage-range conversions.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

use crate::{AiBudgetAmounts, AiError};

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

pub(super) fn saturating_sub(left: AiBudgetAmounts, right: AiBudgetAmounts) -> AiBudgetAmounts {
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

pub(super) fn amount_from_i64(value: i64) -> Result<u64, AiError> {
    u64::try_from(value).map_err(|_| AiError::PersistenceFailed)
}

pub(super) fn amount_to_i64(value: u64) -> Result<i64, OrmPublicError> {
    i64::try_from(value).map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))
}
