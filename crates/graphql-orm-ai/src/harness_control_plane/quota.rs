//! Lightweight harness quota/plan-limit snapshot, merge, and pooling contracts.

use std::collections::{BTreeMap, BTreeSet};

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, SimpleObject};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{AiError, AiScope, valid_sha256};

use super::{
    AiHarnessDriverKind, AiHarnessInstanceId, MAX_AI_HARNESS_INSTANCES,
    MAX_AI_HARNESS_QUOTA_MODEL_IDS, MAX_AI_HARNESS_QUOTA_WINDOWS, validate_display_text,
    validate_driver_kind, validate_identifier, validate_instance_id, validate_timestamp,
};

/// Granularity of an upstream subscription or plan quota window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiQuotaWindowKind {
    /// Short rolling session window (for example 5-hour burst limit).
    Session,
    /// Rolling or fixed weekly window.
    Weekly,
    /// Monthly billing/plan window.
    Monthly,
    /// Any other driver-defined quota window.
    Other,
}

/// Honest reason quota bars are unavailable or currently degraded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiQuotaUnavailableReason {
    /// Upstream provider/driver exposes no quota interface (never synthesized).
    Unsupported,
    /// Transient probe failure; last valid bars may be retained when the
    /// credential fingerprint is unchanged.
    ProbeFailed,
}

/// Optional plan reset-credit metadata reported alongside quota windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiQuotaResetCreditsView {
    /// Whether reset credits are currently available on the account.
    pub available: bool,
    /// Remaining credit count when reported by the upstream provider.
    pub remaining_credits: Option<i64>,
    /// Next credit replenishment time in Unix seconds, if known.
    pub resets_at: Option<i64>,
}

impl AiQuotaResetCreditsView {
    /// Validates non-negative credit counts and timestamp bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `remaining_credits` or `resets_at`
    /// is negative.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.remaining_credits.is_some_and(|value| value < 0)
            || self.resets_at.is_some_and(|value| value < 0)
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness quota reset credits".to_owned(),
            ));
        }
        Ok(())
    }
}

/// One upstream subscription/plan quota window keyed by stable `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiQuotaWindow {
    /// Stable driver-defined window key used for sparse merges and pooling.
    pub id: String,
    /// Window granularity (`SESSION`, `WEEKLY`, `MONTHLY`, or `OTHER`).
    pub kind: AiQuotaWindowKind,
    /// Human-readable window label.
    pub label: String,
    /// Optional sorted/unique subset of model IDs governed by this window.
    pub model_ids: Option<Vec<String>>,
    /// Consumed percentage clamped to `0.0..=100.0`.
    pub used_percent: f64,
    /// Next reset time in Unix seconds, if known.
    pub resets_at: Option<i64>,
    /// Nominal window length in positive minutes, if known.
    pub window_duration_mins: Option<i64>,
}

impl AiQuotaWindow {
    /// Creates a validated quota window with `used_percent` clamped to
    /// `0.0..=100.0`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `used_percent` is non-finite
    /// (`NaN`/infinity) or any identifier, label, model ID, reset timestamp,
    /// or duration violates bounds.
    pub fn new(
        id: impl Into<String>,
        kind: AiQuotaWindowKind,
        label: impl Into<String>,
        model_ids: Option<Vec<String>>,
        used_percent: f64,
        resets_at: Option<i64>,
        window_duration_mins: Option<i64>,
    ) -> Result<Self, AiError> {
        if !used_percent.is_finite() {
            return Err(AiError::InvalidInput(
                "AI harness quota used_percent must be finite".to_owned(),
            ));
        }
        let window = Self {
            id: id.into(),
            kind,
            label: label.into(),
            model_ids,
            used_percent: used_percent.clamp(0.0, 100.0),
            resets_at,
            window_duration_mins,
        };
        window.validate()?;
        Ok(window)
    }

    /// Remaining capacity percentage in `0.0..=100.0`.
    pub fn remaining_percent(&self) -> f64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }

    /// Validates all window fields and bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `id`/`label` are invalid,
    /// `used_percent` is non-finite or outside `0.0..=100.0`, `model_ids`
    /// exceed [`MAX_AI_HARNESS_QUOTA_MODEL_IDS`] or contain duplicates, or
    /// timestamps/durations are out of bounds.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_identifier(&self.id, "quota window id")?;
        validate_display_text(&self.label, "quota window label")?;
        if !self.used_percent.is_finite() || !(0.0..=100.0).contains(&self.used_percent) {
            return Err(AiError::InvalidInput(
                "AI harness quota used_percent must be in 0.0..=100.0".to_owned(),
            ));
        }
        if let Some(resets_at) = self.resets_at {
            validate_timestamp(resets_at, "quota resets_at")?;
        }
        if self.window_duration_mins.is_some_and(|mins| mins <= 0) {
            return Err(AiError::InvalidInput(
                "AI harness quota window_duration_mins must be positive".to_owned(),
            ));
        }
        if let Some(model_ids) = &self.model_ids {
            if model_ids.len() > MAX_AI_HARNESS_QUOTA_MODEL_IDS {
                return Err(AiError::InvalidInput(
                    "AI harness quota window model_ids exceeds limit".to_owned(),
                ));
            }
            let mut seen = BTreeSet::new();
            for model_id in model_ids {
                validate_display_text(model_id, "quota model id")?;
                if !seen.insert(model_id.as_str()) {
                    return Err(AiError::InvalidInput(
                        "duplicate model_id in AI harness quota window".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Lightweight, redacted subscription/plan quota snapshot for one harness
/// instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessQuotaSnapshot {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Measurement timestamp in Unix seconds.
    pub checked_at: i64,
    /// Non-secret 64-character lowercase hex SHA-256 fingerprint of the active
    /// external credential used solely to detect account swaps and invalidate
    /// stale bars.
    pub credential_fingerprint: Option<String>,
    /// True when local usage/quota probing is blocked pending explicit
    /// [`super::AiHarnessUsageAccess::Allowed`] consent.
    pub needs_usage_access: bool,
    /// True when the account has a zero-spend / hard-capped overage setting.
    pub zero_spend_cap: bool,
    /// Present when quota is unsupported or the latest probe failed transiently.
    pub unavailable: Option<AiQuotaUnavailableReason>,
    /// Optional reset-credit metadata.
    pub reset_credits: Option<AiQuotaResetCreditsView>,
    /// Bounded quota windows keyed by unique [`AiQuotaWindow::id`].
    pub windows: Vec<AiQuotaWindow>,
}

impl AiHarnessQuotaSnapshot {
    /// Validates snapshot bounds, window uniqueness, and consent/unsupported
    /// invariants.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on invalid identifiers, duplicate or
    /// over-limit windows, invalid fingerprints, or non-empty windows when
    /// `needs_usage_access` is `true` or `unavailable` is
    /// [`AiQuotaUnavailableReason::Unsupported`].
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_timestamp(self.checked_at, "quota checked_at")?;
        if let Some(fingerprint) = &self.credential_fingerprint
            && !valid_sha256(fingerprint)
        {
            return Err(AiError::InvalidInput(
                "AI harness quota credential_fingerprint must be a 64-character lowercase hex SHA-256 digest"
                    .to_owned(),
            ));
        }
        if let Some(reset_credits) = &self.reset_credits {
            reset_credits.validate()?;
        }
        if self.windows.len() > MAX_AI_HARNESS_QUOTA_WINDOWS {
            return Err(AiError::InvalidInput(
                "AI harness quota snapshot exceeds maximum windows".to_owned(),
            ));
        }
        if (self.needs_usage_access
            || self.unavailable == Some(AiQuotaUnavailableReason::Unsupported))
            && !self.windows.is_empty()
        {
            return Err(AiError::InvalidInput(
                "AI harness quota snapshot cannot include windows when consent is missing or quota is unsupported"
                    .to_owned(),
            ));
        }
        let mut seen = BTreeSet::new();
        for window in &self.windows {
            window.validate()?;
            if !seen.insert(window.id.as_str()) {
                return Err(AiError::InvalidInput(
                    "duplicate window id in AI harness quota snapshot".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Three-state patch directive for optional fields in [`AiHarnessQuotaUpdate`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", content = "value", rename_all = "snake_case")]
pub enum AiQuotaPatch<T> {
    /// Preserve the previous snapshot's value (when credential fingerprint matches).
    #[default]
    Unchanged,
    /// Replace with the provided value.
    Set(T),
    /// Clear the field to `None`.
    Clear,
}

/// Sparse in-band quota update merged into a cached [`AiHarnessQuotaSnapshot`]
/// via [`apply_quota_update`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiHarnessQuotaUpdate {
    /// Stable isolated instance identifier.
    pub instance_id: AiHarnessInstanceId,
    /// Stable driver family identifier.
    pub driver_kind: AiHarnessDriverKind,
    /// Observation timestamp in Unix seconds.
    pub checked_at: i64,
    /// Active external credential fingerprint at observation time.
    ///
    /// A change relative to the previous snapshot clears all prior bars and
    /// reset credits before applying the new windows.
    pub credential_fingerprint: Option<String>,
    /// Optional update to `needs_usage_access`.
    pub needs_usage_access: Option<bool>,
    /// Optional update to `zero_spend_cap`.
    pub zero_spend_cap: Option<bool>,
    /// Optional patch for `unavailable`.
    pub unavailable: AiQuotaPatch<AiQuotaUnavailableReason>,
    /// Optional patch for `reset_credits`.
    pub reset_credits: AiQuotaPatch<AiQuotaResetCreditsView>,
    /// Sparse window updates merged by [`AiQuotaWindow::id`].
    pub windows: Vec<AiQuotaWindow>,
    /// Optional window IDs to remove from the retained window set.
    pub remove_window_ids: Vec<String>,
}

/// Deterministically merges a sparse in-band [`AiHarnessQuotaUpdate`] into an
/// optional previous [`AiHarnessQuotaSnapshot`].
///
/// Behavior:
/// - Validates `previous` (if present) and `update`, requiring matching
///   `instance_id` and `driver_kind`.
/// - If `credential_fingerprint` differs from `previous`, clears all stale
///   windows, `reset_credits`, and `zero_spend_cap` before applying `update`.
/// - If the resulting state has `needs_usage_access == true` or
///   `unavailable == Some(Unsupported)`, clears all windows and reset credits.
/// - Otherwise merges `update.windows` by stable [`AiQuotaWindow::id`],
///   preserving existing window ordering for updated IDs and appending new IDs
///   in deterministic update order.
///
/// # Errors
///
/// Returns [`AiError::InvalidInput`] on mismatched instance/driver identity,
/// invalid timestamps/fingerprints/windows, duplicate window IDs in `update`,
/// or if the merged window count exceeds [`MAX_AI_HARNESS_QUOTA_WINDOWS`].
pub fn apply_quota_update(
    previous: Option<&AiHarnessQuotaSnapshot>,
    update: AiHarnessQuotaUpdate,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    validate_timestamp(update.checked_at, "quota checked_at")?;
    if let Some(fingerprint) = &update.credential_fingerprint
        && !valid_sha256(fingerprint)
    {
        return Err(AiError::InvalidInput(
            "AI harness quota credential_fingerprint must be a 64-character lowercase hex SHA-256 digest"
                .to_owned(),
        ));
    }
    if let AiQuotaPatch::Set(credits) = &update.reset_credits {
        credits.validate()?;
    }
    if update.remove_window_ids.len() > MAX_AI_HARNESS_QUOTA_WINDOWS {
        return Err(AiError::InvalidInput(
            "AI harness quota update remove_window_ids exceeds maximum windows".to_owned(),
        ));
    }
    let mut seen_update_ids = BTreeSet::new();
    for window in &update.windows {
        window.validate()?;
        if !seen_update_ids.insert(window.id.as_str()) {
            return Err(AiError::InvalidInput(
                "duplicate window id in AI harness quota update".to_owned(),
            ));
        }
    }
    for remove_id in &update.remove_window_ids {
        validate_identifier(remove_id, "quota remove_window_id")?;
    }

    let same_credential_prev = match previous {
        Some(prev) => {
            prev.validate()?;
            if prev.instance_id != update.instance_id.as_str()
                || prev.driver_kind != update.driver_kind.as_str()
            {
                return Err(AiError::InvalidInput(
                    "quota update does not match previous snapshot identity".to_owned(),
                ));
            }
            (prev.credential_fingerprint == update.credential_fingerprint).then_some(prev)
        }
        None => None,
    };

    let needs_usage_access = update
        .needs_usage_access
        .unwrap_or_else(|| same_credential_prev.is_some_and(|prev| prev.needs_usage_access));
    let zero_spend_cap = update
        .zero_spend_cap
        .unwrap_or_else(|| same_credential_prev.is_some_and(|prev| prev.zero_spend_cap));
    let unavailable = match update.unavailable {
        AiQuotaPatch::Unchanged => {
            if !update.windows.is_empty() {
                None
            } else {
                same_credential_prev.and_then(|prev| prev.unavailable)
            }
        }
        AiQuotaPatch::Set(reason) => Some(reason),
        AiQuotaPatch::Clear => None,
    };
    let reset_credits = match update.reset_credits {
        AiQuotaPatch::Unchanged => same_credential_prev.and_then(|prev| prev.reset_credits),
        AiQuotaPatch::Set(credits) => Some(credits),
        AiQuotaPatch::Clear => None,
    };

    if needs_usage_access || unavailable == Some(AiQuotaUnavailableReason::Unsupported) {
        let snapshot = AiHarnessQuotaSnapshot {
            instance_id: update.instance_id.into(),
            driver_kind: update.driver_kind.into(),
            checked_at: update.checked_at,
            credential_fingerprint: update.credential_fingerprint,
            needs_usage_access,
            zero_spend_cap: false,
            unavailable,
            reset_credits: None,
            windows: Vec::new(),
        };
        snapshot.validate()?;
        return Ok(snapshot);
    }

    let remove_set: BTreeSet<&str> = update
        .remove_window_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut merged: Vec<AiQuotaWindow> = same_credential_prev
        .map(|prev| {
            prev.windows
                .iter()
                .filter(|window| !remove_set.contains(window.id.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    for incoming in update.windows {
        if let Some(existing) = merged.iter_mut().find(|window| window.id == incoming.id) {
            *existing = incoming;
        } else {
            merged.push(incoming);
        }
    }
    if merged.len() > MAX_AI_HARNESS_QUOTA_WINDOWS {
        return Err(AiError::InvalidInput(
            "merged AI harness quota snapshot exceeds maximum windows".to_owned(),
        ));
    }

    let snapshot = AiHarnessQuotaSnapshot {
        instance_id: update.instance_id.into(),
        driver_kind: update.driver_kind.into(),
        checked_at: update.checked_at,
        credential_fingerprint: update.credential_fingerprint,
        needs_usage_access,
        zero_spend_cap,
        unavailable,
        reset_credits,
        windows: merged,
    };
    snapshot.validate()?;
    Ok(snapshot)
}

/// Resolves the next [`AiHarnessQuotaSnapshot`] after a full quota probe.
///
/// Preserves the last valid bars on transient
/// [`AiQuotaUnavailableReason::ProbeFailed`] **only** when the credential
/// fingerprint matches `previous`, consent was not revoked, and `previous`
/// held valid windows (keeping `previous.checked_at` truthful to when those
/// bars were actually measured while flagging `unavailable = Some(ProbeFailed)`).
///
/// Credential fingerprint changes, `needs_usage_access == true`, or
/// `unavailable == Some(Unsupported)` always clear stale bars immediately.
///
/// # Errors
///
/// Returns [`AiError::InvalidInput`] if either snapshot fails validation or
/// their `instance_id`/`driver_kind` do not match.
pub fn resolve_quota_after_probe(
    previous: Option<&AiHarnessQuotaSnapshot>,
    probed: AiHarnessQuotaSnapshot,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    probed.validate()?;
    let Some(prev) = previous else {
        return Ok(probed);
    };
    prev.validate()?;
    if prev.instance_id != probed.instance_id || prev.driver_kind != probed.driver_kind {
        return Err(AiError::InvalidInput(
            "probed quota snapshot does not match previous snapshot identity".to_owned(),
        ));
    }

    let transient_failure = probed.unavailable == Some(AiQuotaUnavailableReason::ProbeFailed)
        && !probed.needs_usage_access
        && probed.windows.is_empty();
    let can_retain_previous = transient_failure
        && prev.credential_fingerprint == probed.credential_fingerprint
        && !prev.needs_usage_access
        && prev.unavailable != Some(AiQuotaUnavailableReason::Unsupported)
        && !prev.windows.is_empty();

    if can_retain_previous {
        return Ok(AiHarnessQuotaSnapshot {
            instance_id: prev.instance_id.clone(),
            driver_kind: prev.driver_kind.clone(),
            checked_at: prev.checked_at,
            credential_fingerprint: prev.credential_fingerprint.clone(),
            needs_usage_access: false,
            zero_spend_cap: prev.zero_spend_cap,
            unavailable: Some(AiQuotaUnavailableReason::ProbeFailed),
            reset_credits: prev.reset_credits,
            windows: prev.windows.clone(),
        });
    }

    Ok(probed)
}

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
/// Returns [`AiError::InvalidInput`] if any snapshot is invalid, exceeds
/// [`MAX_AI_HARNESS_INSTANCES`], duplicates an `instance_id`, or belongs to a
/// different `driver_kind`.
pub fn pool_harness_quotas(
    driver_kind: AiHarnessDriverKind,
    snapshots: &[AiHarnessQuotaSnapshot],
) -> Result<AiHarnessPooledQuotaView, AiError> {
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

/// Dedicated lightweight host-owned quota/plan-limit service.
///
/// This path returns subscription/plan quota snapshots only and must not
/// trigger session history or usage-log scans. Drivers without an upstream
/// quota interface must return `unavailable = Some(Unsupported)` honestly
/// rather than synthesizing percentages.
#[async_trait]
pub trait AiHarnessQuotaService: Send + Sync {
    /// Reads the latest quota snapshot for one harness instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on failure.
    async fn quota_snapshot(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessQuotaSnapshot, AiError>;

    /// Lists bounded quota snapshots visible to `principal` in `scope`,
    /// optionally filtered to one [`AiHarnessDriverKind`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized or another [`AiError`]
    /// on failure.
    async fn quota_snapshots(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        driver_kind: Option<AiHarnessDriverKind>,
    ) -> Result<Vec<AiHarnessQuotaSnapshot>, AiError>;
}
