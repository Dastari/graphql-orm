use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{OrderDirection, TransactionMode};

use super::audit::{AuditFact, insert_audit, scope_key};
use super::service::OrmAiConfigurationService;
use super::types::AiBudgetReclamationLimits;
use crate::orm_budget::BudgetPeriod;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, principal_kind};
use crate::persistence::{
    AiBudgetCounterRecord, AiBudgetCounterRecordWhereInput, AiBudgetPolicyRecord,
    AiBudgetPolicyRecordWhereInput, AiBudgetReservationRecord,
    AiBudgetReservationRecordOrderByInput, AiBudgetReservationRecordWhereInput, AiRunRecord,
};
use crate::{
    AiBudgetPolicyCapacityView, AiBudgetReservationCapacityView, AiBudgetScopeCapacityView,
    AiConfigurationAction, AiError, AiRunState, AiScope, ReclaimAiBudgetReservationInput,
};

/// Bounded read window used when the deployment has not enabled reclamation.
const DEFAULT_BUDGET_RESERVATION_SCAN: usize = 200;

/// Durable run states that can no longer reconcile their own reservation.
const TERMINAL_RUN_STATES: [&str; 4] = [
    AiRunState::Completed.as_str(),
    AiRunState::Failed.as_str(),
    AiRunState::Cancelled.as_str(),
    AiRunState::RecoveryRequired.as_str(),
];

/// Reservation states that still hold capacity against a policy ceiling.
const UNRESOLVED_RESERVATION_STATES: [&str; 2] = ["reserved", "uncertain"];

impl OrmAiConfigurationService {
    pub(super) async fn budget_scope_capacity_impl(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<AiBudgetScopeCapacityView, AiError> {
        self.require_access(principal, &scope, AiConfigurationAction::ReadBudgetPolicies)
            .await?;
        let now = self.clock.now();
        let reclamation = self.budget_reclamation_limits;
        let requested_window = reclamation.map_or(DEFAULT_BUDGET_RESERVATION_SCAN, |limits| {
            limits.maximum_reservation_scan()
        });
        // Typed ORM queries always honor the database's pagination ceiling.
        // Narrow the administrative window to that ceiling instead of asking
        // for a larger page that the ORM would silently clamp. When the
        // ceiling leaves no room for a look-ahead record, a full page is
        // conservatively reported as truncated.
        let database_maximum = self
            .database
            .pagination_config()
            .max_limit
            .and_then(|maximum| usize::try_from(maximum.max(0)).ok());
        let window =
            database_maximum.map_or(requested_window, |maximum| requested_window.min(maximum));
        let has_lookahead = database_maximum.is_none_or(|maximum| window < maximum);
        let requested_scan = if has_lookahead {
            window.saturating_add(1)
        } else {
            window
        };
        let scan_limit = i64::try_from(requested_scan)
            .map_err(|_| AiError::InvalidConfiguration("invalid scan window".to_owned()))?;
        let exact_scope_key = scope_key(&scope);
        let query_scope = scope.clone();
        let (policies, counters, reservations, run_reclamation_evidence) = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let policies = tx
                        .query::<AiBudgetPolicyRecord>()
                        .filter(AiBudgetPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(exact_scope_key.clone()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(101)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if policies.len() > 100 {
                        return Err(OrmPublicError::new(OrmErrorCode::PageLimitExceeded));
                    }
                    if policies.iter().any(|record| {
                        record.scope_key != exact_scope_key
                            || record.scope_kind != query_scope.kind
                            || record.scope_id != query_scope.id
                            || record.tenant_id != query_scope.tenant_id
                    }) {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }

                    let mut counters = Vec::with_capacity(policies.len());
                    for policy in &policies {
                        let period =
                            crate::orm_budget::budget_period(&policy.interval_kind, now)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let counter = tx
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
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?;
                        counters.push((period, counter));
                    }

                    let tenant_id = Some(match &query_scope.tenant_id {
                        Some(tenant_id) => StringFilter {
                            eq: Some(tenant_id.clone()),
                            ..Default::default()
                        },
                        None => StringFilter {
                            is_null: Some(true),
                            ..Default::default()
                        },
                    });
                    let reservations = tx
                        .query::<AiBudgetReservationRecord>()
                        .filter(AiBudgetReservationRecordWhereInput {
                            scope_kind: Some(StringFilter {
                                eq: Some(query_scope.kind.clone()),
                                ..Default::default()
                            }),
                            scope_id: Some(StringFilter {
                                eq: Some(query_scope.id.clone()),
                                ..Default::default()
                            }),
                            tenant_id,
                            state: Some(StringFilter {
                                in_list: Some(
                                    UNRESOLVED_RESERVATION_STATES
                                        .iter()
                                        .map(|state| (*state).to_owned())
                                        .collect(),
                                ),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiBudgetReservationRecordOrderByInput {
                            created_at: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(scan_limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if reservations
                        .iter()
                        .any(|record| record.tenant_id != query_scope.tenant_id)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }

                    let mut run_reclamation_evidence = Vec::with_capacity(reservations.len());
                    for reservation in &reservations {
                        let run = tx
                            .find_by_id::<AiRunRecord>(&reservation.run_id)
                            .await
                            .map_err(OrmPublicError::from)?;
                        run_reclamation_evidence.push(run.map_or((false, false), |run| {
                            (
                                run.session_id == reservation.session_id
                                    && TERMINAL_RUN_STATES.contains(&run.state.as_str()),
                                run.session_id == reservation.session_id
                                    && run.lease_owner.is_none()
                                    && run.lease_expires_at.is_none(),
                            )
                        }));
                    }
                    Ok((policies, counters, reservations, run_reclamation_evidence))
                })
            })
            .await
            .map_err(map_transaction)?;

        let truncated = if has_lookahead {
            reservations.len() > window
        } else {
            reservations.len() >= window
        };
        let policy_views = policies
            .iter()
            .zip(counters.iter())
            .map(|(policy, (period, counter))| {
                budget_policy_capacity_view(policy, period, counter.as_ref())
            })
            .collect::<Vec<_>>();
        let mut uncertain_reservation_count = 0_i64;
        let mut reserved_reservation_count = 0_i64;
        let mut expired_reservation_count = 0_i64;
        let mut reclaimable_reservation_count = 0_i64;
        let mut reservation_views = Vec::with_capacity(reservations.len().min(window));
        for (record, (run_terminal, run_lease_free)) in reservations
            .iter()
            .take(window)
            .zip(run_reclamation_evidence)
        {
            let view = budget_reservation_capacity_view(
                record,
                run_terminal,
                run_lease_free,
                now,
                reclamation,
            );
            if record.state == "uncertain" {
                uncertain_reservation_count = uncertain_reservation_count.saturating_add(1);
            } else {
                reserved_reservation_count = reserved_reservation_count.saturating_add(1);
            }
            if view.expired {
                expired_reservation_count = expired_reservation_count.saturating_add(1);
            }
            if view.reclaimable {
                reclaimable_reservation_count = reclaimable_reservation_count.saturating_add(1);
            }
            reservation_views.push(view);
        }
        Ok(AiBudgetScopeCapacityView {
            policies: policy_views,
            uncertain_reservation_count,
            reserved_reservation_count,
            expired_reservation_count,
            reclaimable_reservation_count,
            reservations: reservation_views,
            truncated,
        })
    }

    pub(super) async fn reclaim_budget_reservation_impl(
        &self,
        principal: &AuthPrincipal,
        input: ReclaimAiBudgetReservationInput,
    ) -> Result<AiBudgetReservationCapacityView, AiError> {
        self.require_recent_mfa(principal)?;
        let scope: AiScope = input.scope.clone().into();
        self.require_access(
            principal,
            &scope,
            AiConfigurationAction::ManageBudgetReclamation,
        )
        .await?;
        let limits = self.budget_reclamation_limits.ok_or_else(|| {
            AiError::InvalidConfiguration(
                "budget reservation reclamation is not enabled".to_owned(),
            )
        })?;
        if input.expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid budget reservation version".to_owned(),
            ));
        }
        let now = self.clock.now();
        let reclaimable_before = now
            .checked_sub(limits.minimum_expired_age())
            .ok_or_else(|| AiError::InvalidConfiguration("budget time overflow".to_owned()))?
            .unix_timestamp();
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let reservation_id = input.reservation_id;
        let expected_version = input.expected_version;
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let record = tx
                        .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if record.scope_kind != scope.kind
                        || record.scope_id != scope.id
                        || record.tenant_id != scope.tenant_id
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if record.row_version != expected_version
                        || !UNRESOLVED_RESERVATION_STATES.contains(&record.state.as_str())
                        || record.expires_at > reclaimable_before
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    // Authoritative evidence: the owning run reached a durable
                    // terminal state and holds no lease, so no worker can ever
                    // reconcile this reservation from its own transport
                    // knowledge.
                    let run = tx
                        .find_by_id::<AiRunRecord>(&record.run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if run.session_id != record.session_id
                        || !TERMINAL_RUN_STATES.contains(&run.state.as_str())
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let previous_state = record.state.clone();
                    let updated =
                        crate::orm_budget::commit_stranded_reservation(tx, &record, now).await?;
                    insert_audit(
                        tx,
                        AuditFact {
                            actor_principal_kind: &actor_kind,
                            actor_subject: &actor_subject,
                            action: "ai.budget_reservation.reclaim",
                            resource_kind: "budget_reservation",
                            resource_reference: &updated.id.to_string(),
                            outcome: "allowed",
                            reason_code: if previous_state == "uncertain" {
                                "expired_uncertain_reservation_committed"
                            } else {
                                "expired_reserved_reservation_committed"
                            },
                            policy_version: Some(updated.row_version.to_string()),
                        },
                    )
                    .await?;
                    Ok(updated)
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(budget_reclaimed_reservation_view(&updated))
    }
}

fn budget_policy_capacity_view(
    policy: &AiBudgetPolicyRecord,
    period: &BudgetPeriod,
    counter: Option<&AiBudgetCounterRecord>,
) -> AiBudgetPolicyCapacityView {
    AiBudgetPolicyCapacityView {
        policy_id: policy.id,
        interval_kind: policy.interval_kind.clone(),
        enabled: policy.enabled,
        period_key: counter.map(|_| period.key.clone()),
        period_started_at: counter.map(|_| period.started_at),
        period_ends_at: counter.map(|_| period.ends_at),
        reserved_input_tokens: counter.map_or(0, |row| row.reserved_input_tokens),
        reserved_output_tokens: counter.map_or(0, |row| row.reserved_output_tokens),
        reserved_tool_units: counter.map_or(0, |row| row.reserved_tool_units),
        reserved_image_units: counter.map_or(0, |row| row.reserved_image_units),
        reserved_cost_microunits: counter.map_or(0, |row| row.reserved_cost_microunits),
        reserved_runs: counter.map_or(0, |row| row.reserved_runs),
        committed_input_tokens: counter.map_or(0, |row| row.committed_input_tokens),
        committed_output_tokens: counter.map_or(0, |row| row.committed_output_tokens),
        committed_tool_units: counter.map_or(0, |row| row.committed_tool_units),
        committed_image_units: counter.map_or(0, |row| row.committed_image_units),
        committed_cost_microunits: counter.map_or(0, |row| row.committed_cost_microunits),
        committed_runs: counter.map_or(0, |row| row.committed_runs),
        maximum_input_tokens: policy.maximum_input_tokens,
        maximum_output_tokens: policy.maximum_output_tokens,
        maximum_tool_units: policy.maximum_tool_units,
        maximum_image_units: policy.maximum_image_units,
        maximum_cost_microunits: policy.maximum_cost_microunits,
        maximum_runs: policy.maximum_runs,
    }
}

fn budget_reservation_capacity_view(
    record: &AiBudgetReservationRecord,
    run_terminal: bool,
    run_lease_free: bool,
    now: time::OffsetDateTime,
    reclamation: Option<AiBudgetReclamationLimits>,
) -> AiBudgetReservationCapacityView {
    let expired = record.expires_at <= now.unix_timestamp();
    let reclaimable = run_terminal
        && run_lease_free
        && reclamation.is_some_and(|limits| {
            now.checked_sub(limits.minimum_expired_age())
                .is_some_and(|threshold| record.expires_at <= threshold.unix_timestamp())
        });
    AiBudgetReservationCapacityView {
        id: record.id,
        run_id: record.run_id,
        state: record.state.clone(),
        expires_at: record.expires_at,
        created_at: record.created_at,
        expired,
        run_terminal,
        reclaimable,
        reserved_input_tokens: record.reserved_input_tokens,
        reserved_output_tokens: record.reserved_output_tokens,
        reserved_tool_units: record.reserved_tool_units,
        reserved_image_units: record.reserved_image_units,
        reserved_cost_microunits: record.reserved_cost_microunits,
        reserved_runs: record.reserved_runs,
        row_version: record.row_version,
    }
}

fn budget_reclaimed_reservation_view(
    record: &AiBudgetReservationRecord,
) -> AiBudgetReservationCapacityView {
    AiBudgetReservationCapacityView {
        id: record.id,
        run_id: record.run_id,
        state: record.state.clone(),
        expires_at: record.expires_at,
        created_at: record.created_at,
        expired: true,
        run_terminal: true,
        reclaimable: false,
        reserved_input_tokens: record.reserved_input_tokens,
        reserved_output_tokens: record.reserved_output_tokens,
        reserved_tool_units: record.reserved_tool_units,
        reserved_image_units: record.reserved_image_units,
        reserved_cost_microunits: record.reserved_cost_microunits,
        reserved_runs: record.reserved_runs,
        row_version: record.row_version,
    }
}
