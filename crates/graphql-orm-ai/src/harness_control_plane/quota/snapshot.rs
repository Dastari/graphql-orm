//! Quota window and snapshot models with validation invariants.

use std::collections::BTreeSet;

use async_graphql::{Enum, SimpleObject};
use serde::{Deserialize, Serialize};

use crate::{AiError, valid_sha256};

use super::super::{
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
        if self.driver_kind == super::super::AiHarnessDriverKind::ANTIGRAVITY
            && (self.credential_fingerprint.is_some()
                || self.zero_spend_cap
                || self.reset_credits.is_some()
                || !self.windows.is_empty()
                || (!self.needs_usage_access
                    && self.unavailable != Some(AiQuotaUnavailableReason::Unsupported)))
        {
            return Err(AiError::InvalidInput(
                "quota data and credential fingerprints are prohibited for `antigravity` harnesses"
                    .to_owned(),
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
