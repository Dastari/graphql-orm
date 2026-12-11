//! Atomic budget reservation transaction for [`OrmAiBudgetService`].

use agql_auth::ResolvedPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{BoolFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::amounts::{amount_to_i64, checked_add};
use super::counters::{counter_committed, counter_create, counter_reserved, counter_update};
use super::periods::{BudgetPeriod, budget_period, canonical_second};
use super::policy::{policy_applies, policy_scope_integrity, validate_policy_capacity};
use super::records::record_to_reservation;
use super::service::OrmAiBudgetService;
use super::validation::{reservation_matches_request, validate_budget_session, validate_run_fence};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::principal_identity;
use crate::persistence::{
    AiBudgetCounterRecord, AiBudgetCounterRecordWhereInput, AiBudgetPolicyRecord,
    AiBudgetPolicyRecordWhereInput, AiBudgetReservationRecord, AiBudgetReservationRecordWhereInput,
    AiRunRecord, AiSessionRecord, CreateAiBudgetReservationRecordInput,
};
use crate::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationRequest, AiBudgetReservationState,
    AiError,
};

#[derive(Clone, Debug)]
struct CounterPlan {
    policy: AiBudgetPolicyRecord,
    period: BudgetPeriod,
    existing: Option<AiBudgetCounterRecord>,
    next_reserved: AiBudgetAmounts,
    committed: AiBudgetAmounts,
}

impl OrmAiBudgetService {
    #[allow(
        clippy::result_large_err,
        reason = "budget reservation distinguishes business refusals from ORM failures that allow a fresh transaction"
    )]
    pub(super) async fn reserve_once(
        &self,
        principal: ResolvedPrincipal,
        request: AiBudgetReservationRequest,
        now: OffsetDateTime,
    ) -> Result<Result<AiBudgetReservation, AiError>, TransactionError> {
        let limits = self.limits;
        let (principal_kind, principal_subject) = principal_identity(principal.principal());
        let principal_subject = principal_subject.to_owned();
        let principal_reference = principal.reference().clone();
        let canonical_expiry = canonical_second(request.expires_at);
        let scope = request.scope.clone();
        let mut policy_scope_keys = vec![crate::ai_scope_key(&scope)];
        if scope.tenant_id.is_some() {
            let mut tenant_wildcard_scope = scope.clone();
            tenant_wildcard_scope.tenant_id = None;
            policy_scope_keys.push(crate::ai_scope_key(&tenant_wildcard_scope));
        }
        let idempotency_key = request.idempotency_key.clone();
        let database = self.database.clone();

        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let run = tx
                        .find_by_id::<AiRunRecord>(&request.run_id.0)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(run) = run else {
                        return Ok(Err(AiError::Conflict));
                    };
                    // The reservation is the last durable fence before
                    // provider transport: the run's lease must belong to the
                    // store's current live epoch.
                    let live = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    if run.recovery_epoch_id != Some(live) {
                        return Ok(Err(AiError::Conflict));
                    }
                    if let Err(error) = validate_run_fence(
                        &run,
                        &principal_reference,
                        &request,
                        now,
                        canonical_expiry,
                    ) {
                        return Ok(Err(error));
                    }
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&request.session_id.0)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(session) = session else {
                        return Ok(Err(AiError::Conflict));
                    };
                    if let Err(error) =
                        validate_budget_session(&session, &principal_reference, &request.scope)
                    {
                        return Ok(Err(error));
                    }

                    let existing = tx
                        .query::<AiBudgetReservationRecord>()
                        .filter(AiBudgetReservationRecordWhereInput {
                            principal_kind: Some(StringFilter {
                                eq: Some(principal_kind.clone()),
                                ..Default::default()
                            }),
                            principal_subject: Some(StringFilter {
                                eq: Some(principal_subject.clone()),
                                ..Default::default()
                            }),
                            idempotency_key: Some(StringFilter {
                                eq: Some(idempotency_key),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if existing.len() > 1 {
                        return Ok(Err(AiError::PersistenceFailed));
                    }
                    if let Some(existing) = existing.into_iter().next() {
                        if !reservation_matches_request(
                            &existing,
                            &principal_kind,
                            &principal_subject,
                            &request,
                            canonical_expiry,
                        ) || existing.state != AiBudgetReservationState::Reserved.as_str()
                        {
                            return Ok(Err(AiError::Conflict));
                        }
                        return Ok(record_to_reservation(&existing));
                    }

                    let policies = tx
                        .query::<AiBudgetPolicyRecord>()
                        .filter(AiBudgetPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                in_list: Some(policy_scope_keys),
                                ..Default::default()
                            }),
                            enabled: Some(BoolFilter {
                                eq: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit((limits.maximum_applicable_policies + 1) as i64)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if policies.len() > limits.maximum_applicable_policies {
                        return Ok(Err(AiError::InvalidConfiguration(
                            "too many AI budget policies for one scope".to_owned(),
                        )));
                    }
                    if policies
                        .iter()
                        .any(|policy| !policy_scope_integrity(policy, &scope))
                    {
                        return Ok(Err(AiError::InvalidConfiguration(
                            "invalid AI budget policy scope binding".to_owned(),
                        )));
                    }
                    let policies = policies
                        .into_iter()
                        .filter(|policy| {
                            policy_applies(policy, &scope, &principal_kind, &principal_subject)
                        })
                        .collect::<Vec<_>>();
                    if policies.is_empty() {
                        return Ok(Err(AiError::BudgetDenied));
                    }
                    if policies.len() > limits.maximum_applicable_policies {
                        return Ok(Err(AiError::InvalidConfiguration(
                            "too many applicable AI budget policies".to_owned(),
                        )));
                    }

                    let mut plans = Vec::with_capacity(policies.len());
                    for policy in policies {
                        let period = match budget_period(&policy.interval_kind, now) {
                            Ok(period) => period,
                            Err(error) => return Ok(Err(error)),
                        };
                        let counters = tx
                            .query::<AiBudgetCounterRecord>()
                            .filter(AiBudgetCounterRecordWhereInput {
                                budget_policy_id: Some(UuidFilter {
                                    eq: Some(policy.id),
                                    ..Default::default()
                                }),
                                period_key: Some(StringFilter {
                                    eq: Some(period.key.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if counters.len() > 1 {
                            return Ok(Err(AiError::PersistenceFailed));
                        }
                        let existing = counters.into_iter().next();
                        let reserved = match existing.as_ref().map(counter_reserved).transpose() {
                            Ok(value) => value.unwrap_or_default(),
                            Err(error) => return Ok(Err(error)),
                        };
                        let committed = match existing.as_ref().map(counter_committed).transpose() {
                            Ok(value) => value.unwrap_or_default(),
                            Err(error) => return Ok(Err(error)),
                        };
                        let next_reserved = match checked_add(reserved, request.estimate) {
                            Ok(value) => value,
                            Err(error) => return Ok(Err(error)),
                        };
                        if let Err(error) =
                            validate_policy_capacity(&policy, next_reserved, committed)
                        {
                            return Ok(Err(error));
                        }
                        plans.push(CounterPlan {
                            policy,
                            period,
                            existing,
                            next_reserved,
                            committed,
                        });
                    }

                    let mut counter_ids = Vec::with_capacity(plans.len());
                    for plan in plans {
                        let updated = if let Some(existing) = plan.existing {
                            let update = counter_update(
                                plan.policy.row_version,
                                &plan.period,
                                plan.next_reserved,
                                plan.committed,
                            )?;
                            match tx
                                .compare_and_swap::<AiBudgetCounterRecord>(
                                    &existing.id,
                                    existing.row_version,
                                    AiBudgetCounterRecordWhereInput::default(),
                                    update,
                                )
                                .await
                                .map_err(OrmPublicError::from)?
                            {
                                ConditionalUpdateOutcome::Updated(record) => record,
                                ConditionalUpdateOutcome::NotFound
                                | ConditionalUpdateOutcome::Conflict => {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                        } else {
                            tx.insert::<AiBudgetCounterRecord>(counter_create(
                                plan.policy.id,
                                plan.policy.row_version,
                                &plan.period,
                                plan.next_reserved,
                            )?)
                            .await
                            .map_err(OrmPublicError::from)?
                        };
                        counter_ids.push(updated.id);
                    }

                    let budget_counter_ids = serde_json::to_value(counter_ids)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let record = tx
                        .insert::<AiBudgetReservationRecord>(CreateAiBudgetReservationRecordInput {
                            budget_counter_ids,
                            scope_kind: request.scope.kind,
                            scope_id: request.scope.id,
                            tenant_id: request.scope.tenant_id,
                            principal_kind,
                            principal_subject,
                            session_id: request.session_id.0,
                            run_id: request.run_id.0,
                            attempt_id: request.attempt_id,
                            lease_generation: request.lease_generation,
                            provider_kind: request.provider_kind.as_str().to_owned(),
                            provider_model: request.model,
                            reasoning_effort: request.reasoning_effort.as_str().to_owned(),
                            pricing_policy_version: request.pricing_policy_version,
                            reserved_input_tokens: amount_to_i64(request.estimate.input_tokens)?,
                            reserved_output_tokens: amount_to_i64(request.estimate.output_tokens)?,
                            reserved_tool_units: amount_to_i64(request.estimate.tool_units)?,
                            reserved_image_units: amount_to_i64(request.estimate.image_units)?,
                            reserved_cost_microunits: amount_to_i64(
                                request.estimate.cost_microunits,
                            )?,
                            reserved_runs: amount_to_i64(request.estimate.runs)?,
                            actual_input_tokens: None,
                            actual_cached_input_tokens: None,
                            actual_output_tokens: None,
                            actual_tool_units: None,
                            actual_image_units: None,
                            actual_cost_microunits: None,
                            actual_runs: None,
                            idempotency_key: request.idempotency_key,
                            state: AiBudgetReservationState::Reserved.as_str().to_owned(),
                            expires_at: canonical_expiry.unix_timestamp(),
                            reconciled_at: None,
                            settlement_examined_at: 0,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok(record_to_reservation(&record))
                })
            })
            .await
    }
}
