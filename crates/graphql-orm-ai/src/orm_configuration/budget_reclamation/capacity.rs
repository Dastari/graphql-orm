//! Bounded AI budget scope capacity inspection queries.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{OrderDirection, TransactionMode};

use super::super::audit::scope_key;
use super::super::service::OrmAiConfigurationService;
use super::reclaim::{TERMINAL_RUN_STATES, UNRESOLVED_RESERVATION_STATES};
use super::views::{BudgetScopeCapacitySnapshot, budget_scope_capacity_view};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiBudgetCounterRecord, AiBudgetCounterRecordWhereInput, AiBudgetPolicyRecord,
    AiBudgetPolicyRecordWhereInput, AiBudgetReservationRecord,
    AiBudgetReservationRecordOrderByInput, AiBudgetReservationRecordWhereInput, AiRunRecord,
};
use crate::{AiBudgetScopeCapacityView, AiConfigurationAction, AiError, AiScope};

/// Bounded read window used when the deployment has not enabled reclamation.
const DEFAULT_BUDGET_RESERVATION_SCAN: usize = 200;

impl OrmAiConfigurationService {
    pub(in crate::orm_configuration) async fn budget_scope_capacity_impl(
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

        Ok(budget_scope_capacity_view(BudgetScopeCapacitySnapshot {
            policies,
            counters,
            reservations,
            run_reclamation_evidence,
            window,
            has_lookahead,
            now,
            reclamation,
        }))
    }
}
