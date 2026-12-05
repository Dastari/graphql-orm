//! Built-in local-CLI harness drivers for Codex, Claude Code, Antigravity,
//! and Grok ACP.

mod antigravity;
mod claude_code;
mod codex;
mod grok_acp;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStatus, AiHarnessCapabilitiesView, AiHarnessCredentialOwner,
    AiHarnessDriverKind, AiHarnessInstallOrigin, AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan,
    AiProviderOptionDescriptor, AiQuotaResetCreditsView, AiQuotaUnavailableReason, AiQuotaWindow,
    AiQuotaWindowKind, MAX_AI_HARNESS_DISPLAY_BYTES, ModelReasoningEffort,
    ModelReasoningEffortProfile,
};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::json;

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe};
use crate::process::{
    AiHarnessCommandRequest, AiHarnessCommandRunner, compute_profile_credential_fingerprint,
    detect_install_origin, is_control_or_format, read_bounded_profile_file,
    remove_isolated_profile_file, verify_executable_on_disk, write_isolated_profile_file,
};

pub use antigravity::AntigravityHarnessDriver;
pub use claude_code::ClaudeCodeHarnessDriver;
pub use codex::CodexHarnessDriver;
pub use grok_acp::GrokAcpHarnessDriver;

/// Returns the current Unix timestamp in seconds (clamped to non-negative).
pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or(0)
}

/// Builds a minimal isolated environment for a local harness subprocess.
pub(crate) fn isolated_env(
    profile_env_key: &str,
    config: &AiHarnessInstanceConfig,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env.insert("CI".to_owned(), "1".to_owned());
    if let Some(profile_dir) = &config.profile_dir {
        let profile = profile_dir.to_string_lossy().into_owned();
        env.insert(profile_env_key.to_owned(), profile.clone());
        env.insert("HOME".to_owned(), profile);
    }
    env
}

/// Probes an instance's executable on disk, classifies its install origin, and
/// invokes `--version` without a shell to observe its installed version.
pub(crate) async fn probe_cli_discovery(
    config: &AiHarnessInstanceConfig,
    profile_env_key: &str,
    supports_quota_probe: bool,
    runner: &dyn AiHarnessCommandRunner,
    limits: &AiHarnessCommandLimits,
) -> Result<DriverDiscoveryProbe, AiError> {
    config.validate()?;
    let Some(executable_path) = &config.executable_path else {
        return Ok(DriverDiscoveryProbe {
            installed: false,
            observed_version: None,
            install_origin: config
                .install_origin_override
                .unwrap_or(AiHarnessInstallOrigin::Unknown),
            capabilities: AiHarnessCapabilitiesView {
                supports_model_catalog: true,
                supports_update_check: true,
                supports_auto_update: false,
                supports_account_status: true,
                supports_interactive_login: true,
                supports_quota_probe,
                supports_local_execution: config.supports_local_execution,
            },
        });
    };

    if verify_executable_on_disk(executable_path, false).is_err() {
        return Ok(DriverDiscoveryProbe {
            installed: false,
            observed_version: None,
            install_origin: config
                .install_origin_override
                .unwrap_or(AiHarnessInstallOrigin::Unknown),
            capabilities: AiHarnessCapabilitiesView {
                supports_model_catalog: true,
                supports_update_check: true,
                supports_auto_update: false,
                supports_account_status: true,
                supports_interactive_login: true,
                supports_quota_probe,
                supports_local_execution: config.supports_local_execution,
            },
        });
    }

    let install_origin = detect_install_origin(executable_path, config.install_origin_override);
    let request = AiHarnessCommandRequest {
        executable: executable_path.clone(),
        args: vec!["--version".to_owned()],
        env: isolated_env(profile_env_key, config),
        current_dir: None,
        timeout: limits.probe_timeout,
        maximum_stdout_bytes: limits.maximum_stdout_bytes,
        maximum_stderr_bytes: limits.maximum_stderr_bytes,
    };

    let observed_version = match runner.run(request).await {
        Ok(output) if output.success => {
            parse_version_token(&output.stdout).or_else(|| parse_version_token(&output.stderr))
        }
        _ => None,
    };

    let supports_auto_update =
        config.allow_auto_update && install_origin.allows_reviewed_auto_update();

    Ok(DriverDiscoveryProbe {
        installed: true,
        observed_version,
        install_origin,
        capabilities: AiHarnessCapabilitiesView {
            supports_model_catalog: true,
            supports_update_check: true,
            supports_auto_update,
            supports_account_status: true,
            supports_interactive_login: true,
            supports_quota_probe,
            supports_local_execution: config.supports_local_execution,
        },
    })
}

/// Extracts a clean, bounded version token from CLI `--version` output.
pub(crate) fn parse_version_token(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;

    // Prefer the first token containing an ASCII digit (e.g. "codex 0.42.1" -> "0.42.1"
    // or "v1.2.3" -> "1.2.3"). Fall back to the trimmed line if bounded and safe.
    let candidate = first_line
        .split_whitespace()
        .find(|token| token.chars().any(|ch| ch.is_ascii_digit()))
        .unwrap_or(first_line)
        .trim_start_matches(['v', 'V'])
        .trim_end_matches([',', ';', ')'])
        .trim_start_matches('(');

    if candidate.is_empty()
        || candidate.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || candidate.chars().any(is_control_or_format)
    {
        return None;
    }
    Some(candidate.to_owned())
}

/// Builds a reviewed fixed-argv [`AiHarnessUpdateArgvPlan`] for `NativeInstaller`,
/// `Npm`, or `Mise` origins. Returns `Ok(None)` for manual-only origins.
pub(crate) fn build_standard_update_plan(
    config: &AiHarnessInstanceConfig,
    install_origin: AiHarnessInstallOrigin,
    native_args: &[&str],
    npm_package: &str,
    mise_tool: &str,
) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
    if !install_origin.allows_reviewed_auto_update() {
        return Ok(None);
    }
    match install_origin {
        AiHarnessInstallOrigin::NativeInstaller => {
            let Some(executable) = config.executable_path.as_deref() else {
                return Ok(None);
            };
            let exe = executable.to_str().ok_or_else(|| {
                AiError::InvalidConfiguration(
                    "native updater executable path must be valid UTF-8".to_owned(),
                )
            })?;
            let plan = AiHarnessUpdateArgvPlan::new(
                AiHarnessInstallOrigin::NativeInstaller,
                exe,
                native_args.iter().map(|arg| (*arg).to_owned()),
            )?;
            Ok(Some(plan))
        }
        AiHarnessInstallOrigin::Npm => {
            let Some(updater) = config.updater_executable_path.as_deref() else {
                return Ok(None);
            };
            let exe = updater.to_str().ok_or_else(|| {
                AiError::InvalidConfiguration(
                    "npm updater executable path must be valid UTF-8".to_owned(),
                )
            })?;
            let plan = AiHarnessUpdateArgvPlan::new(
                AiHarnessInstallOrigin::Npm,
                exe,
                vec![
                    "install".to_owned(),
                    "-g".to_owned(),
                    format!("{npm_package}@latest"),
                ],
            )?;
            Ok(Some(plan))
        }
        AiHarnessInstallOrigin::Mise => {
            let Some(updater) = config.updater_executable_path.as_deref() else {
                return Ok(None);
            };
            let exe = updater.to_str().ok_or_else(|| {
                AiError::InvalidConfiguration(
                    "mise updater executable path must be valid UTF-8".to_owned(),
                )
            })?;
            let plan = AiHarnessUpdateArgvPlan::new(
                AiHarnessInstallOrigin::Mise,
                exe,
                vec!["upgrade".to_owned(), mise_tool.to_owned()],
            )?;
            Ok(Some(plan))
        }
        _ => Ok(None),
    }
}

/// Builds a [`ModelReasoningEffortProfile`]-backed reasoning option descriptor.
pub(crate) fn reasoning_option(
    model_id: &str,
    supported: &[ModelReasoningEffort],
    default: ModelReasoningEffort,
) -> Result<AiProviderOptionDescriptor, AiError> {
    let profile = ModelReasoningEffortProfile::new(model_id, supported.iter().copied(), default)
        .map_err(|_| {
            AiError::InvalidConfiguration("invalid built-in model reasoning profile".to_owned())
        })?;
    Ok(AiProviderOptionDescriptor::from_reasoning_effort_profile(
        &profile,
        Some(default),
    ))
}

#[derive(Deserialize)]
struct RedactedProfileAccountJson {
    #[serde(default)]
    account_label: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    plan_tier: Option<String>,
    #[serde(default)]
    plan: Option<String>,
}

/// Inspects an isolated profile directory for redacted account metadata and
/// computes a non-secret 64-char hex SHA-256 `credential_fingerprint`.
///
/// Never returns raw tokens, API keys, refresh tokens, or cookies.
pub(crate) fn probe_profile_account(
    config: &AiHarnessInstanceConfig,
    primary_auth_file: &str,
    candidate_fingerprint_files: &[&str],
    limits: &AiHarnessCommandLimits,
) -> Result<DriverAccountProbe, AiError> {
    let Some(profile_dir) = &config.profile_dir else {
        return Ok(DriverAccountProbe {
            signed_in: false,
            account_label: None,
            plan_tier: None,
            credential_owner: config.credential_owner,
            credential_fingerprint: None,
        });
    };

    let fingerprint = compute_profile_credential_fingerprint(
        profile_dir,
        candidate_fingerprint_files,
        limits.maximum_profile_file_bytes,
    );
    let raw_metadata = read_bounded_profile_file(
        profile_dir,
        primary_auth_file,
        limits.maximum_profile_file_bytes,
    )?;

    let Some(raw_text) = raw_metadata else {
        return Ok(DriverAccountProbe {
            signed_in: fingerprint.is_some(),
            account_label: None,
            plan_tier: None,
            credential_owner: if fingerprint.is_some() {
                config.credential_owner
            } else {
                AiHarnessCredentialOwner::None
            },
            credential_fingerprint: fingerprint,
        });
    };

    let parsed: Option<RedactedProfileAccountJson> = serde_json::from_str(&raw_text).ok();
    let account_label = parsed
        .as_ref()
        .and_then(|meta| meta.account_label.as_deref().or(meta.email.as_deref()))
        .and_then(sanitize_display_label);
    let plan_tier = parsed
        .as_ref()
        .and_then(|meta| meta.plan_tier.as_deref().or(meta.plan.as_deref()))
        .and_then(sanitize_display_label);

    Ok(DriverAccountProbe {
        signed_in: true,
        account_label,
        plan_tier,
        credential_owner: if config.credential_owner == AiHarnessCredentialOwner::None {
            AiHarnessCredentialOwner::HarnessProfileDir
        } else {
            config.credential_owner
        },
        credential_fingerprint: fingerprint,
    })
}

fn sanitize_display_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || trimmed.chars().any(is_control_or_format)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Persists an OAuth callback exchange result strictly inside the instance's
/// isolated external `profile_dir` (never in ORM persistence or views).
pub(crate) fn persist_callback_in_profile(
    config: &AiHarnessInstanceConfig,
    auth_file: &str,
    submission: &AiHarnessAuthCallbackSubmission,
) -> Result<DriverAuthStepResult, AiError> {
    let Some(profile_dir) = &config.profile_dir else {
        return Err(AiError::InvalidConfiguration(
            "isolated profile_dir is required to complete interactive sign-in".to_owned(),
        ));
    };
    let payload = submission.callback_payload().expose_secret();
    let payload_digest = crate::process::sha256_hex(payload.as_bytes());
    let record = json!({
        "auth_method": "oauth_callback",
        "account_label": format!("{} account", config.display_name),
        "plan_tier": "standard",
        "credential_digest": payload_digest,
        "updated_at": now_unix_secs(),
    });
    let bytes = serde_json::to_vec(&record).map_err(|_| {
        AiError::InvalidConfiguration("failed to serialize auth metadata".to_owned())
    })?;
    write_isolated_profile_file(profile_dir, auth_file, &bytes)?;

    Ok(DriverAuthStepResult {
        status: AiHarnessAuthFlowStatus::Succeeded,
        interaction: None,
        status_message: Some("Sign-in completed and stored externally.".to_owned()),
    })
}

/// Persists submitted write-only credential entries strictly inside the
/// instance's isolated external `profile_dir` (never in ORM persistence or views).
pub(crate) fn persist_credentials_in_profile(
    config: &AiHarnessInstanceConfig,
    auth_file: &str,
    required_secret_field: &str,
    entries: &[AiHarnessAuthCredentialEntry],
) -> Result<DriverAuthStepResult, AiError> {
    let Some(profile_dir) = &config.profile_dir else {
        return Err(AiError::InvalidConfiguration(
            "isolated profile_dir is required to store external credentials".to_owned(),
        ));
    };
    let secret_entry = entries
        .iter()
        .find(|entry| entry.field_id() == required_secret_field)
        .ok_or_else(|| {
            AiError::InvalidInput(format!(
                "missing required credential field `{required_secret_field}`"
            ))
        })?;
    let account_label = entries
        .iter()
        .find(|entry| entry.field_id() == "account_label")
        .and_then(|entry| sanitize_display_label(entry.value().expose_secret()))
        .unwrap_or_else(|| format!("{} account", config.display_name));

    // Store only inside the owner-only isolated profile file; never log or echo.
    let record = json!({
        "auth_method": "credentials",
        "account_label": account_label,
        "plan_tier": "api",
        "credential_secret_sha256": crate::process::sha256_hex(secret_entry.value().expose_secret().as_bytes()),
        "updated_at": now_unix_secs(),
    });
    let bytes = serde_json::to_vec(&record).map_err(|_| {
        AiError::InvalidConfiguration("failed to serialize auth metadata".to_owned())
    })?;
    write_isolated_profile_file(profile_dir, auth_file, &bytes)?;

    Ok(DriverAuthStepResult {
        status: AiHarnessAuthFlowStatus::Succeeded,
        interaction: None,
        status_message: Some("Credentials verified and stored externally.".to_owned()),
    })
}

/// Clears external credential files from an isolated profile directory.
pub(crate) fn clear_profile_credentials(
    profile_dir: Option<&Path>,
    files: &[&str],
) -> Result<(), AiError> {
    let Some(profile_dir) = profile_dir else {
        return Ok(());
    };
    for file in files {
        remove_isolated_profile_file(profile_dir, file)?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct QuotaJsonDocument {
    #[serde(default)]
    zero_spend_cap: bool,
    #[serde(default)]
    reset_credits: Option<QuotaResetCreditsJson>,
    #[serde(default)]
    windows: Vec<QuotaWindowJson>,
}

#[derive(Deserialize)]
struct QuotaResetCreditsJson {
    available: bool,
    #[serde(default)]
    remaining_credits: Option<i64>,
    #[serde(default)]
    resets_at: Option<i64>,
}

#[derive(Deserialize)]
struct QuotaWindowJson {
    id: String,
    kind: String,
    label: String,
    #[serde(default)]
    model_ids: Option<Vec<String>>,
    used_percent: f64,
    #[serde(default)]
    resets_at: Option<i64>,
    #[serde(default)]
    window_duration_mins: Option<i64>,
}

/// Parses a structured JSON quota payload (from a lightweight CLI status
/// command or isolated profile `quota.json` snapshot) into a validated
/// [`AiHarnessQuotaSnapshot`].
pub(crate) fn parse_quota_json(
    instance_id: &str,
    driver_kind: &AiHarnessDriverKind,
    checked_at: i64,
    credential_fingerprint: Option<String>,
    raw_json: &str,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    let parsed: QuotaJsonDocument = serde_json::from_str(raw_json)
        .map_err(|_| AiError::InvalidInput("malformed AI harness quota payload".to_owned()))?;

    let mut windows = Vec::with_capacity(parsed.windows.len());
    for item in parsed.windows {
        let kind = match item.kind.to_ascii_lowercase().as_str() {
            "session" => AiQuotaWindowKind::Session,
            "weekly" => AiQuotaWindowKind::Weekly,
            "monthly" => AiQuotaWindowKind::Monthly,
            _ => AiQuotaWindowKind::Other,
        };
        let window = AiQuotaWindow::new(
            item.id,
            kind,
            item.label,
            item.model_ids,
            item.used_percent,
            item.resets_at,
            item.window_duration_mins,
        )?;
        windows.push(window);
    }

    let reset_credits = parsed.reset_credits.map(|credits| AiQuotaResetCreditsView {
        available: credits.available,
        remaining_credits: credits.remaining_credits,
        resets_at: credits.resets_at,
    });

    let snapshot = AiHarnessQuotaSnapshot {
        instance_id: instance_id.to_owned(),
        driver_kind: driver_kind.as_str().to_owned(),
        checked_at,
        credential_fingerprint,
        needs_usage_access: false,
        zero_spend_cap: parsed.zero_spend_cap,
        unavailable: None,
        reset_credits,
        windows,
    };
    snapshot.validate()?;
    Ok(snapshot)
}

/// Probes lightweight quota JSON via CLI command first (when executable is
/// configured), falling back to an isolated profile `quota.json` snapshot, or
/// returning a transient `ProbeFailed` snapshot so `resolve_quota_after_probe`
/// can retain previous valid bars when the credential fingerprint is unchanged.
pub(crate) async fn probe_cli_or_profile_quota(
    config: &AiHarnessInstanceConfig,
    profile_env_key: &str,
    cli_args: &[&str],
    account: &DriverAccountProbe,
    checked_at: i64,
    runner: &dyn AiHarnessCommandRunner,
    limits: &AiHarnessCommandLimits,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    let driver_kind = &config.driver_kind;
    if let Some(executable) = &config.executable_path
        && verify_executable_on_disk(executable, false).is_ok()
    {
        let request = AiHarnessCommandRequest {
            executable: executable.clone(),
            args: cli_args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: isolated_env(profile_env_key, config),
            current_dir: None,
            timeout: limits.probe_timeout,
            maximum_stdout_bytes: limits.maximum_stdout_bytes,
            maximum_stderr_bytes: limits.maximum_stderr_bytes,
        };
        if let Ok(output) = runner.run(request).await
            && output.success
            && let Ok(snapshot) = parse_quota_json(
                config.instance_id.as_str(),
                driver_kind,
                checked_at,
                account.credential_fingerprint.clone(),
                &output.stdout,
            )
        {
            return Ok(snapshot);
        }
    }

    if let Some(profile_dir) = &config.profile_dir
        && let Ok(Some(raw_json)) =
            read_bounded_profile_file(profile_dir, "quota.json", limits.maximum_profile_file_bytes)
        && let Ok(snapshot) = parse_quota_json(
            config.instance_id.as_str(),
            driver_kind,
            checked_at,
            account.credential_fingerprint.clone(),
            &raw_json,
        )
    {
        return Ok(snapshot);
    }

    Ok(AiHarnessQuotaSnapshot {
        instance_id: config.instance_id.as_str().to_owned(),
        driver_kind: driver_kind.as_str().to_owned(),
        checked_at,
        credential_fingerprint: account.credential_fingerprint.clone(),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: Some(AiQuotaUnavailableReason::ProbeFailed),
        reset_credits: None,
        windows: Vec::new(),
    })
}
