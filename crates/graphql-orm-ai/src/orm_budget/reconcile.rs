//! Atomic budget reconciliation transaction for [`OrmAiBudgetService`].

use agql_auth::ResolvedPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::amounts::{amount_to_i64, checked_add, checked_sub};
use super::counters::{counter_amount_update, counter_committed, counter_reserved};
use super::records::{
    parse_reservation_state, record_to_reconciliation_result, reservation_amounts,
    reservation_counter_ids,
};
use super::service::OrmAiBudgetService;
use super::usage::{existing_usage_matches_details, resolve_policy_cache_savings};
use super::validation::{
    match_existing_reconciliation, validate_reconciliation_actual, validate_reconciliation_fence,
    validate_usage_recording_details,
};
use crate::orm_support::principal_identity;
use crate::persistence::{
    AiBudgetCounterRecord, AiBudgetCounterRecordWhereInput, AiBudgetReservationRecord,
    AiBudgetReservationRecordWhereInput, AiRunRecord, AiUsageEntryRecord,
    CreateAiUsageEntryRecordInput, UpdateAiBudgetReservationRecordInput,
};
use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiBudgetReconciliationResult,
    AiBudgetReservationState, AiError, AiUsageRecordingDetails,
};

impl OrmAiBudgetService {
    #[allow(
        clippy::result_large_err,
        reason = "budget reconciliation distinguishes its business outcome from a retryable or terminal ORM failure"
    )]
    pub(super) async fn reconcile_once(
        &self,
        principal: ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
        details: AiUsageRecordingDetails,
        now: OffsetDateTime,
    ) -> Result<Result<AiBudgetReconciliationResult, AiError>, TransactionError> {
        let (principal_kind, principal_subject) = principal_identity(principal.principal());
        let principal_subject = principal_subject.to_owned();
        let principal_reference = principal.reference().clone();
        let database = self.database.clone();

        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    // Usage and counters are runtime writes: they stay closed
                    // while the recovery epoch is closed, including for a
                    // cancelled attempt that settles after its lease ended.
                    let live = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let record = tx
                        .find_by_id::<AiBudgetReservationRecord>(&reconciliation.reservation_id.0)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(record) = record else {
                        return Ok(Err(AiError::NotFound));
                    };
                    if record.principal_kind != principal_kind
                        || record.principal_subject != principal_subject
                    {
                        return Ok(Err(AiError::NotFound));
                    }
                    let state = match parse_reservation_state(&record.state) {
                        Ok(state) => state,
                        Err(error) => return Ok(Err(error)),
                    };
                    if let Some(result) =
                        match_existing_reconciliation(&record, state, &reconciliation)
                    {
                        if let Ok(reconciled) = &result
                            && state == AiBudgetReservationState::Committed
                            && details != AiUsageRecordingDetails::default()
                        {
                            if let Err(error) = validate_usage_recording_details(
                                reconciliation.outcome,
                                reconciliation.actual,
                                reconciliation.cached_input_tokens,
                                &details,
                            ) {
                                return Ok(Err(error));
                            }
                            if !existing_usage_matches_details(tx, record.id, &details).await? {
                                return Ok(Err(AiError::Conflict));
                            }
                            let _ = reconciled;
                        }
                        return Ok(result);
                    }
                    if !matches!(
                        state,
                        AiBudgetReservationState::Reserved | AiBudgetReservationState::Uncertain
                    ) {
                        return Ok(Err(AiError::Conflict));
                    }
                    if state == AiBudgetReservationState::Uncertain
                        && reconciliation.outcome == AiBudgetReconciliationOutcome::ReleaseUnused
                    {
                        return Ok(Err(AiError::Conflict));
                    }

                    let run = tx
                        .find_by_id::<AiRunRecord>(&record.run_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(run) = run else {
                        return Ok(Err(AiError::Conflict));
                    };
                    // The attempt must have been leased under the current live
                    // epoch. Cancellation relaxes only lease ownership, never
                    // this binding.
                    if run.recovery_epoch_id != Some(live) {
                        return Ok(Err(AiError::Conflict));
                    }
                    if let Err(error) = validate_reconciliation_fence(
                        &run,
                        &record,
                        &principal_reference,
                        &reconciliation,
                        now,
                    ) {
                        return Ok(Err(error));
                    }

                    let reserved = match reservation_amounts(&record) {
                        Ok(value) => value,
                        Err(error) => return Ok(Err(error)),
                    };
                    let actual = match validate_reconciliation_actual(
                        reserved,
                        reconciliation.actual,
                        reconciliation.cached_input_tokens,
                        reconciliation.outcome,
                    ) {
                        Ok(value) => value,
                        Err(error) => return Ok(Err(error)),
                    };
                    if let Err(error) = validate_usage_recording_details(
                        reconciliation.outcome,
                        actual,
                        reconciliation.cached_input_tokens,
                        &details,
                    ) {
                        return Ok(Err(error));
                    }
                    let counter_ids = match reservation_counter_ids(&record) {
                        Ok(value) => value,
                        Err(error) => return Ok(Err(error)),
                    };

                    let mut counter_plans = Vec::with_capacity(counter_ids.len());
                    if reconciliation.outcome != AiBudgetReconciliationOutcome::MarkUncertain {
                        for counter_id in counter_ids {
                            let counter = tx
                                .find_by_id::<AiBudgetCounterRecord>(&counter_id)
                                .await
                                .map_err(OrmPublicError::from)?;
                            let Some(counter) = counter else {
                                return Ok(Err(AiError::PersistenceFailed));
                            };
                            let counter_reserved = match counter_reserved(&counter) {
                                Ok(value) => value,
                                Err(error) => return Ok(Err(error)),
                            };
                            let counter_committed = match counter_committed(&counter) {
                                Ok(value) => value,
                                Err(error) => return Ok(Err(error)),
                            };
                            let next_reserved = match checked_sub(counter_reserved, reserved) {
                                Ok(value) => value,
                                Err(error) => return Ok(Err(error)),
                            };
                            let next_committed = if let Some(actual) = actual {
                                match checked_add(counter_committed, actual) {
                                    Ok(value) => value,
                                    Err(error) => return Ok(Err(error)),
                                }
                            } else {
                                counter_committed
                            };
                            counter_plans.push((counter, next_reserved, next_committed));
                        }
                    }

                    let now_seconds = now.unix_timestamp();
                    for (counter, next_reserved, next_committed) in counter_plans {
                        let update = counter_amount_update(next_reserved, next_committed)?;
                        match tx
                            .compare_and_swap::<AiBudgetCounterRecord>(
                                &counter.id,
                                counter.row_version,
                                AiBudgetCounterRecordWhereInput::default(),
                                update,
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(_) => {}
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        }
                    }

                    let next_state = match reconciliation.outcome {
                        AiBudgetReconciliationOutcome::Commit => {
                            AiBudgetReservationState::Committed.as_str()
                        }
                        AiBudgetReconciliationOutcome::ReleaseUnused => {
                            AiBudgetReservationState::Released.as_str()
                        }
                        AiBudgetReconciliationOutcome::MarkUncertain => {
                            AiBudgetReservationState::Uncertain.as_str()
                        }
                    };
                    let actual_input = actual
                        .map(|value| amount_to_i64(value.input_tokens))
                        .transpose()?;
                    let actual_cached_input = reconciliation
                        .cached_input_tokens
                        .map(amount_to_i64)
                        .transpose()?;
                    let actual_output = actual
                        .map(|value| amount_to_i64(value.output_tokens))
                        .transpose()?;
                    let actual_tools = actual
                        .map(|value| amount_to_i64(value.tool_units))
                        .transpose()?;
                    let actual_images = actual
                        .map(|value| amount_to_i64(value.image_units))
                        .transpose()?;
                    let actual_cost = actual
                        .map(|value| amount_to_i64(value.cost_microunits))
                        .transpose()?;
                    let actual_runs = actual.map(|value| amount_to_i64(value.runs)).transpose()?;
                    if let Some(actual) = actual
                        && reconciliation.outcome == AiBudgetReconciliationOutcome::Commit
                    {
                        let resolved_cache_savings = match details.cache_savings_microunits {
                            Some(explicit) => Some(amount_to_i64(explicit)?),
                            None => {
                                resolve_policy_cache_savings(
                                    tx,
                                    &record,
                                    reconciliation.cached_input_tokens.unwrap_or_default(),
                                )
                                .await?
                            }
                        };
                        tx.insert::<AiUsageEntryRecord>(CreateAiUsageEntryRecordInput {
                            id: Uuid::new_v4(),
                            budget_reservation_id: record.id,
                            scope_kind: record.scope_kind.clone(),
                            scope_id: record.scope_id.clone(),
                            tenant_id: record.tenant_id.clone(),
                            principal_kind: record.principal_kind.clone(),
                            principal_subject: record.principal_subject.clone(),
                            session_id: Some(record.session_id),
                            run_id: Some(record.run_id),
                            provider_kind: record.provider_kind.clone(),
                            provider_model: record.provider_model.clone(),
                            input_tokens: amount_to_i64(actual.input_tokens)?,
                            cached_input_tokens: actual_cached_input.unwrap_or_default(),
                            cache_write_input_tokens: amount_to_i64(
                                details.cache_write_input_tokens,
                            )?,
                            output_tokens: amount_to_i64(actual.output_tokens)?,
                            reasoning_output_tokens: amount_to_i64(
                                details.reasoning_output_tokens,
                            )?,
                            harness_kind: details
                                .harness_kind
                                .as_ref()
                                .map(|kind| kind.as_str().to_owned()),
                            provider_instance_id: details
                                .provider_instance_id
                                .as_ref()
                                .map(|id| id.as_str().to_owned()),
                            tool_units: amount_to_i64(actual.tool_units)?,
                            image_units: amount_to_i64(actual.image_units)?,
                            cost_microunits: Some(amount_to_i64(actual.cost_microunits)?),
                            cache_savings_microunits: resolved_cache_savings,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    let updated = match tx
                        .compare_and_swap::<AiBudgetReservationRecord>(
                            &record.id,
                            record.row_version,
                            AiBudgetReservationRecordWhereInput::default(),
                            UpdateAiBudgetReservationRecordInput {
                                actual_input_tokens: Some(actual_input),
                                actual_cached_input_tokens: Some(actual_cached_input),
                                actual_output_tokens: Some(actual_output),
                                actual_tool_units: Some(actual_tools),
                                actual_image_units: Some(actual_images),
                                actual_cost_microunits: Some(actual_cost),
                                actual_runs: Some(actual_runs),
                                state: Some(next_state.to_owned()),
                                reconciled_at: Some(Some(now_seconds)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(record) => record,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    Ok(record_to_reconciliation_result(&updated))
                })
            })
            .await
    }
}
