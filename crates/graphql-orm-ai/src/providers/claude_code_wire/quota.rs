//! Optional projection of validated Claude rate-limit notifications.

use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::mpsc;

use super::AiClaudeCodeWireProcess;
use crate::{
    AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessQuotaUpdate, AiQuotaPatch, AiQuotaWindow,
    AiQuotaWindowKind, MAX_AI_USAGE_TIMESTAMP_SECONDS, ProviderError,
};

impl AiClaudeCodeWireProcess {
    /// Opts this process into best-effort, bounded delivery of numeric five-hour
    /// and seven-day quota observations after init attestation and prompt replay.
    /// A closed or full channel drops the observation without affecting the turn.
    ///
    /// Use a private channel for the authorized instance and credential generation.
    /// Observations carry no credential fingerprint or authority. Recheck consent,
    /// identity and freshness before applying them to a control-plane host. Drop
    /// queued updates on revocation or credential rotation.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] if the registration lacks
    /// an isolated instance ID or it differs from the observer's expected ID.
    pub fn with_quota_observer(
        mut self,
        expected_instance: &AiHarnessInstanceId,
        observer: mpsc::Sender<AiHarnessQuotaUpdate>,
    ) -> Result<Self, ProviderError> {
        if self.registration.provider_instance_id() != Some(expected_instance) {
            return Err(ProviderError::InvalidConfiguration(
                "Claude Code quota observer requires a matching registered instance".to_owned(),
            ));
        }
        self.quota_observer = Some(observer);
        Ok(self)
    }
}

// Protocol validation runs independently, including when observation is disabled.
// Never copy provider strings, guess consumption from status, or widen a scoped limit.
pub(super) fn quota_update(
    value: &Value,
    instance: &AiHarnessInstanceId,
) -> Option<AiHarnessQuotaUpdate> {
    let info = value.get("rate_limit_info")?;
    if !matches!(
        info["status"].as_str()?,
        "allowed" | "allowed_warning" | "rejected"
    ) {
        return None;
    }
    let (id, kind, label, minutes) = match info["rateLimitType"].as_str()? {
        "five_hour" => ("five_hour", AiQuotaWindowKind::Session, "5 hours", 300),
        "seven_day" => ("seven_day", AiQuotaWindowKind::Weekly, "7 days", 10_080),
        _ => return None,
    };
    let fraction = info["utilization"].as_f64()?;
    if !(0.0..=1.0).contains(&fraction) {
        return None;
    }
    let checked_at = OffsetDateTime::now_utc().unix_timestamp();
    let resets_at = match info.get("resetsAt") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let reset = value.as_i64()?;
            // Keep Unix seconds bounded even when a consumer enables time/large-dates.
            if reset <= checked_at || reset > MAX_AI_USAGE_TIMESTAMP_SECONDS {
                return None;
            }
            Some(reset)
        }
    };
    let window = AiQuotaWindow::new(
        id,
        kind,
        label,
        None,
        fraction * 100.0,
        resets_at,
        Some(minutes),
    )
    .ok()?;
    Some(AiHarnessQuotaUpdate {
        instance_id: instance.clone(),
        driver_kind: AiHarnessDriverKind::claude_code(),
        checked_at,
        credential_fingerprint: None,
        needs_usage_access: None,
        zero_spend_cap: None,
        unavailable: AiQuotaPatch::Unchanged,
        reset_credits: AiQuotaPatch::Unchanged,
        windows: vec![window],
        remove_window_ids: Vec::new(),
    })
}
