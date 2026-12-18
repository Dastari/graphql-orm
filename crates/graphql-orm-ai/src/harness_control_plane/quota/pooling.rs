//! Multi-instance quota pooling views and aggregation.

use std::collections::{BTreeMap, BTreeSet};

use async_graphql::SimpleObject;
use serde::{Deserialize, Serialize};

use crate::AiError;

use super::super::{AiHarnessDriverKind, MAX_AI_HARNESS_INSTANCES};
use super::snapshot::{AiHarnessQuotaSnapshot, AiQuotaUnavailableReason, AiQuotaWindowKind};

/// One instance's contribution inside a pooled quota window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiPooledQuotaInstanceWindowView {
    /// Contributing instance identifier.
    pub instance_id: String,
    /// Consumed percentage in `0.0..=100.0`.
    pub used_percent: f64,
    /// Remaining percentage in `0.0..=100.0`.
    pub remaining_percent: f64,
    /// Next reset time in Unix seconds, if known.
    pub resets_at: Option<i64>,
    /// Nominal window length in minutes, if known.
    pub window_duration_mins: Option<i64>,
    /// True when this instance's bars are retained from an earlier probe after
    /// a transient `PROBE_FAILED` error.
    pub stale: bool,
}

/// Aggregated multi-instance quota bar for one stable window ID.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessPooledQuotaWindowView {
    /// Stable driver-defined window key.
    pub window_id: String,
    /// Window granularity.
    pub kind: AiQuotaWindowKind,
    /// Display label from the first contributing instance.
    pub label: String,
    /// Optional model IDs governing this window.
    pub model_ids: Option<Vec<String>>,
    /// Number of instances contributing to this pooled window.
    pub instance_count: i32,
    /// Pooled remaining capacity percentage across contributing instances
    /// (`0.0..=100.0`).
    pub pooled_remaining_percent: f64,
    /// Pooled consumed capacity percentage (`0.0..=100.0`).
    pub pooled_used_percent: f64,
    /// Earliest upcoming reset timestamp in Unix seconds among instances with
    /// consumed quota (or earliest known reset timestamp if all are at 0% used).
    pub next_reset_at: Option<i64>,
    /// Pooled remaining percentage points regained at `next_reset_at`.
    pub next_reset_gain_percent: Option<f64>,
    /// Per-instance breakdown in deterministic `instance_id` order.
    pub instances: Vec<AiPooledQuotaInstanceWindowView>,
}

/// Multi-instance pooled quota summary for one [`AiHarnessDriverKind`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessPooledQuotaView {
    /// Driver family aggregated by this summary.
    pub driver_kind: String,
    /// Total instances supplied for this driver.
    pub total_instance_count: i32,
    /// Number of instances that contributed at least one valid window.
    pub contributing_instance_count: i32,
    /// Number of instances blocked on consent (`needs_usage_access`).
    pub needs_usage_access_count: i32,
    /// Number of instances with `unavailable = Some(Unsupported)` or
    /// `ProbeFailed` without retained windows.
    pub unavailable_instance_count: i32,
    /// Pooled windows grouped by stable `window_id` in deterministic order.
    pub windows: Vec<AiHarnessPooledQuotaWindowView>,
}

/// Aggregates remaining capacity across multiple isolated instances of one
/// [`AiHarnessDriverKind`].
///
/// - Rejects duplicate `instance_id`s, mismatched `driver_kind`s, or more than
///   [`MAX_AI_HARNESS_INSTANCES`] snapshots.
/// - Excludes instances requiring usage consent or reporting `Unsupported`,
///   while honestly counting them in `needs_usage_access_count` and
///   `unavailable_instance_count`.
/// - Pools equal-weight remaining capacity across all contributing instances
///   for each stable `window_id` and calculates `next_reset_at` and
///   `next_reset_gain_percent`.
///
/// # Errors
///
/// Returns [`AiError::InvalidInput`] if `driver_kind` is
/// [`AiHarnessDriverKind::ANTIGRAVITY`] (pooling is prohibited even for empty
/// or single-instance inputs), if any snapshot is invalid, exceeds
/// [`MAX_AI_HARNESS_INSTANCES`], duplicates an `instance_id`, or belongs to a
/// different `driver_kind`.
pub fn pool_harness_quotas(
    driver_kind: AiHarnessDriverKind,
    snapshots: &[AiHarnessQuotaSnapshot],
) -> Result<AiHarnessPooledQuotaView, AiError> {
    if driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
        return Err(AiError::InvalidInput(
            "quota pooling is prohibited for `antigravity` harnesses".to_owned(),
        ));
    }
    if snapshots.len() > MAX_AI_HARNESS_INSTANCES {
        return Err(AiError::InvalidInput(
            "too many harness quota snapshots to pool".to_owned(),
        ));
    }
    let mut seen_instances = BTreeSet::new();
    let mut ordered_snapshots = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        snapshot.validate()?;
        if snapshot.driver_kind != driver_kind.as_str() {
            return Err(AiError::InvalidInput(
                "cannot pool quota snapshots from different driver kinds".to_owned(),
            ));
        }
        if !seen_instances.insert(snapshot.instance_id.as_str()) {
            return Err(AiError::InvalidInput(
                "duplicate instance_id in harness quota pooling".to_owned(),
            ));
        }
        ordered_snapshots.push(snapshot);
    }
    ordered_snapshots.sort_by(|left, right| left.instance_id.cmp(&right.instance_id));

    struct GroupAccumulator {
        kind: AiQuotaWindowKind,
        label: String,
        model_ids: Option<Vec<String>>,
        instances: Vec<AiPooledQuotaInstanceWindowView>,
    }

    let mut groups: BTreeMap<String, GroupAccumulator> = BTreeMap::new();
    let mut contributing_instance_count = 0_i32;
    let mut needs_usage_access_count = 0_i32;
    let mut unavailable_instance_count = 0_i32;

    for snapshot in &ordered_snapshots {
        if snapshot.needs_usage_access {
            needs_usage_access_count += 1;
            continue;
        }
        if snapshot.unavailable == Some(AiQuotaUnavailableReason::Unsupported)
            || (snapshot.unavailable == Some(AiQuotaUnavailableReason::ProbeFailed)
                && snapshot.windows.is_empty())
        {
            unavailable_instance_count += 1;
            continue;
        }
        if !snapshot.windows.is_empty() {
            contributing_instance_count += 1;
        }
        let stale = snapshot.unavailable == Some(AiQuotaUnavailableReason::ProbeFailed);
        for window in &snapshot.windows {
            match groups.entry(window.id.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(GroupAccumulator {
                        kind: window.kind,
                        label: window.label.clone(),
                        model_ids: window.model_ids.clone(),
                        instances: vec![AiPooledQuotaInstanceWindowView {
                            instance_id: snapshot.instance_id.clone(),
                            used_percent: window.used_percent,
                            remaining_percent: window.remaining_percent(),
                            resets_at: window.resets_at,
                            window_duration_mins: window.window_duration_mins,
                            stale,
                        }],
                    });
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let existing = slot.get_mut();
                    if existing.kind != window.kind || existing.model_ids != window.model_ids {
                        return Err(AiError::InvalidInput(
                            "cannot pool quota windows with matching id but mismatched kind or model_ids"
                                .to_owned(),
                        ));
                    }
                    existing.instances.push(AiPooledQuotaInstanceWindowView {
                        instance_id: snapshot.instance_id.clone(),
                        used_percent: window.used_percent,
                        remaining_percent: window.remaining_percent(),
                        resets_at: window.resets_at,
                        window_duration_mins: window.window_duration_mins,
                        stale,
                    });
                }
            }
        }
    }

    let mut pooled_windows = Vec::with_capacity(groups.len());
    for (window_id, group) in groups {
        let count = group.instances.len();
        let count_f64 = count as f64;
        let remaining_sum: f64 = group
            .instances
            .iter()
            .map(|item| item.remaining_percent)
            .sum();
        let pooled_remaining_percent = (remaining_sum / count_f64).clamp(0.0, 100.0);
        let pooled_used_percent = (100.0 - pooled_remaining_percent).clamp(0.0, 100.0);

        let earliest_consumed_reset = group
            .instances
            .iter()
            .filter(|item| item.used_percent > 0.0)
            .filter_map(|item| item.resets_at)
            .min();
        let next_reset_at = earliest_consumed_reset.or_else(|| {
            group
                .instances
                .iter()
                .filter_map(|item| item.resets_at)
                .min()
        });
        let next_reset_gain_percent = next_reset_at.map(|reset_ts| {
            let regained: f64 = group
                .instances
                .iter()
                .filter(|item| item.resets_at == Some(reset_ts))
                .map(|item| item.used_percent)
                .sum();
            (regained / count_f64).clamp(0.0, 100.0)
        });

        pooled_windows.push(AiHarnessPooledQuotaWindowView {
            window_id,
            kind: group.kind,
            label: group.label,
            model_ids: group.model_ids,
            instance_count: i32::try_from(count).unwrap_or(i32::MAX),
            pooled_remaining_percent,
            pooled_used_percent,
            next_reset_at,
            next_reset_gain_percent,
            instances: group.instances,
        });
    }

    Ok(AiHarnessPooledQuotaView {
        driver_kind: driver_kind.into(),
        total_instance_count: i32::try_from(ordered_snapshots.len()).unwrap_or(i32::MAX),
        contributing_instance_count,
        needs_usage_access_count,
        unavailable_instance_count,
        windows: pooled_windows,
    })
}
