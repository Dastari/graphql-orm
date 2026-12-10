//! Capacity and reservation view assembly for budget reclamation.

use super::super::types::AiBudgetReclamationLimits;
use crate::orm_budget::BudgetPeriod;
use crate::persistence::{AiBudgetCounterRecord, AiBudgetPolicyRecord, AiBudgetReservationRecord};
use crate::{
    AiBudgetPolicyCapacityView, AiBudgetReservationCapacityView, AiBudgetScopeCapacityView,
};

pub(super) struct BudgetScopeCapacitySnapshot {
    pub(super) policies: Vec<AiBudgetPolicyRecord>,
    pub(super) counters: Vec<(BudgetPeriod, Option<AiBudgetCounterRecord>)>,
    pub(super) reservations: Vec<AiBudgetReservationRecord>,
    pub(super) run_reclamation_evidence: Vec<(bool, bool)>,
    pub(super) window: usize,
    pub(super) has_lookahead: bool,
    pub(super) now: time::OffsetDateTime,
    pub(super) reclamation: Option<AiBudgetReclamationLimits>,
}

pub(super) fn budget_scope_capacity_view(
    snapshot: BudgetScopeCapacitySnapshot,
) -> AiBudgetScopeCapacityView {
    let BudgetScopeCapacitySnapshot {
        policies,
        counters,
        reservations,
        run_reclamation_evidence,
        window,
        has_lookahead,
        now,
        reclamation,
    } = snapshot;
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
    AiBudgetScopeCapacityView {
        policies: policy_views,
        uncertain_reservation_count,
        reserved_reservation_count,
        expired_reservation_count,
        reclaimable_reservation_count,
        reservations: reservation_views,
        truncated,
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

pub(super) fn budget_reclaimed_reservation_view(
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
