//! Sparse in-band quota updates and probe-result resolution.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{AiError, valid_sha256};

use super::super::{
    AiHarnessDriverKind, AiHarnessInstanceId, MAX_AI_HARNESS_QUOTA_WINDOWS, validate_identifier,
    validate_timestamp,
};
use super::snapshot::{
    AiHarnessQuotaSnapshot, AiQuotaResetCreditsView, AiQuotaUnavailableReason, AiQuotaWindow,
};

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
/// Returns [`AiError::InvalidInput`] for `antigravity` harnesses (quota
/// updates/merges are prohibited), on mismatched instance/driver identity,
/// invalid timestamps/fingerprints/windows, duplicate window IDs in `update`,
/// or if the merged window count exceeds [`MAX_AI_HARNESS_QUOTA_WINDOWS`].
pub fn apply_quota_update(
    previous: Option<&AiHarnessQuotaSnapshot>,
    update: AiHarnessQuotaUpdate,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    if update.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY
        || previous.is_some_and(|prev| prev.driver_kind == AiHarnessDriverKind::ANTIGRAVITY)
    {
        return Err(AiError::InvalidInput(
            "quota updates are prohibited for `antigravity` harnesses".to_owned(),
        ));
    }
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
/// Returns [`AiError::InvalidInput`] for `antigravity` harnesses (quota
/// probing and cache retention are prohibited), if either snapshot fails
/// validation, or if their `instance_id`/`driver_kind` do not match.
pub fn resolve_quota_after_probe(
    previous: Option<&AiHarnessQuotaSnapshot>,
    probed: AiHarnessQuotaSnapshot,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    if probed.driver_kind == AiHarnessDriverKind::ANTIGRAVITY
        || previous.is_some_and(|prev| prev.driver_kind == AiHarnessDriverKind::ANTIGRAVITY)
    {
        return Err(AiError::InvalidInput(
            "quota probing is prohibited for `antigravity` harnesses".to_owned(),
        ));
    }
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
