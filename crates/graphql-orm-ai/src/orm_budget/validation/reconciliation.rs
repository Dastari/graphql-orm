//! Budget reconciliation replay matching, actual usage, and sub-channel checks.

use super::super::records::{record_to_reconciliation_result, reservation_actual, stored_amounts};
use crate::persistence::AiBudgetReservationRecord;
use crate::{
    AiBudgetAmounts, AiBudgetReconciliation, AiBudgetReconciliationOutcome,
    AiBudgetReconciliationResult, AiBudgetReservationState, AiError, AiUsageRecordingDetails,
};

pub(in crate::orm_budget) fn match_existing_reconciliation(
    record: &AiBudgetReservationRecord,
    state: AiBudgetReservationState,
    reconciliation: &AiBudgetReconciliation,
) -> Option<Result<AiBudgetReconciliationResult, AiError>> {
    let expected_state = match reconciliation.outcome {
        AiBudgetReconciliationOutcome::Commit => AiBudgetReservationState::Committed,
        AiBudgetReconciliationOutcome::ReleaseUnused => AiBudgetReservationState::Released,
        AiBudgetReconciliationOutcome::MarkUncertain => AiBudgetReservationState::Uncertain,
    };
    if state != expected_state {
        return None;
    }
    let actual = match reservation_actual(record) {
        Ok(actual) => actual,
        Err(error) => return Some(Err(error)),
    };
    if actual != reconciliation.actual {
        return Some(Err(AiError::Conflict));
    }
    let expected_cached_input = match reconciliation
        .cached_input_tokens
        .map(i64::try_from)
        .transpose()
    {
        Ok(value) => value,
        Err(_) => {
            return Some(Err(AiError::InvalidInput(
                "cached input exceeds storage".to_owned(),
            )));
        }
    };
    if record.actual_cached_input_tokens != expected_cached_input {
        return Some(Err(AiError::Conflict));
    }
    Some(record_to_reconciliation_result(record))
}

pub(in crate::orm_budget) fn validate_usage_recording_details(
    outcome: AiBudgetReconciliationOutcome,
    actual: Option<AiBudgetAmounts>,
    cached_input_tokens: Option<u64>,
    details: &AiUsageRecordingDetails,
) -> Result<(), AiError> {
    match outcome {
        AiBudgetReconciliationOutcome::Commit => {
            let actual = actual.ok_or_else(|| {
                AiError::InvalidInput("committed budget usage is required".to_owned())
            })?;
            let cached = cached_input_tokens.unwrap_or_default();
            let input_subchannels = cached
                .checked_add(details.cache_write_input_tokens)
                .ok_or_else(|| {
                    AiError::InvalidInput("input token sub-channel overflow".to_owned())
                })?;
            if input_subchannels > actual.input_tokens {
                return Err(AiError::InvalidInput(
                    "cached and cache-write input tokens exceed total input usage".to_owned(),
                ));
            }
            if details.reasoning_output_tokens > actual.output_tokens {
                return Err(AiError::InvalidInput(
                    "reasoning output tokens exceed total output usage".to_owned(),
                ));
            }
            let _ = i64::try_from(details.cache_write_input_tokens).map_err(|_| {
                AiError::InvalidInput("usage sub-channel exceeds storage".to_owned())
            })?;
            let _ = i64::try_from(details.reasoning_output_tokens).map_err(|_| {
                AiError::InvalidInput("usage sub-channel exceeds storage".to_owned())
            })?;
            if let Some(savings) = details.cache_savings_microunits {
                let _ = i64::try_from(savings).map_err(|_| {
                    AiError::InvalidInput("cache savings exceeds storage".to_owned())
                })?;
            }
            Ok(())
        }
        AiBudgetReconciliationOutcome::ReleaseUnused
        | AiBudgetReconciliationOutcome::MarkUncertain => {
            if details.cache_write_input_tokens != 0
                || details.reasoning_output_tokens != 0
                || details.cache_savings_microunits.is_some()
            {
                return Err(AiError::InvalidInput(
                    "non-committed budget reconciliation cannot include usage sub-channels"
                        .to_owned(),
                ));
            }
            Ok(())
        }
    }
}

pub(in crate::orm_budget) fn validate_reconciliation_actual(
    reserved: AiBudgetAmounts,
    actual: Option<AiBudgetAmounts>,
    cached_input_tokens: Option<u64>,
    outcome: AiBudgetReconciliationOutcome,
) -> Result<Option<AiBudgetAmounts>, AiError> {
    match outcome {
        AiBudgetReconciliationOutcome::Commit => {
            let actual = actual.ok_or_else(|| {
                AiError::InvalidInput("committed budget usage is required".to_owned())
            })?;
            if actual.runs != reserved.runs {
                return Err(AiError::InvalidInput(
                    "actual budget run count does not match reservation".to_owned(),
                ));
            }
            let cached_input_tokens = cached_input_tokens.ok_or_else(|| {
                AiError::InvalidInput("committed cached-token usage is required".to_owned())
            })?;
            if cached_input_tokens > actual.input_tokens {
                return Err(AiError::InvalidInput(
                    "cached input exceeds total input usage".to_owned(),
                ));
            }
            stored_amounts(actual)?;
            Ok(Some(actual))
        }
        AiBudgetReconciliationOutcome::ReleaseUnused => {
            if actual.is_some() || cached_input_tokens.is_some() {
                return Err(AiError::InvalidInput(
                    "unused budget release cannot include usage".to_owned(),
                ));
            }
            Ok(None)
        }
        AiBudgetReconciliationOutcome::MarkUncertain => {
            if let Some(actual) = actual {
                if actual.runs != reserved.runs {
                    return Err(AiError::InvalidInput(
                        "uncertain budget run count does not match reservation".to_owned(),
                    ));
                }
                if cached_input_tokens.is_some_and(|cached| cached > actual.input_tokens) {
                    return Err(AiError::InvalidInput(
                        "cached input exceeds uncertain input usage".to_owned(),
                    ));
                }
                stored_amounts(actual)?;
            } else if cached_input_tokens.is_some() {
                return Err(AiError::InvalidInput(
                    "cached input requires uncertain usage".to_owned(),
                ));
            }
            Ok(actual)
        }
    }
}
