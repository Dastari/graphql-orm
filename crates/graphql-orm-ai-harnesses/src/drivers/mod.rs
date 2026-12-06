//! Built-in local-CLI harness drivers for Codex, Claude Code, Antigravity,
//! and Grok ACP.
//!
//! All built-in drivers follow a strict fail-closed contract:
//! - Only subcommands verified against each installed CLI's `--help` are ever
//!   executed (recorded in [`ReviewedCliCommands`]).
//! - Children run inside an isolated empty working directory with `env_clear()`
//!   and never inherit the host server's working directory or overwrite `HOME`.
//! - Vendor credential files are read-only for SHA-256 fingerprinting and
//!   redacted metadata only; this crate never writes, truncates, or deletes
//!   vendor credential files directly.
//! - Unverified or unsupported capabilities (interactive sign-in, live model
//!   catalog probing, standalone quota probing) honestly refuse as unsupported
//!   rather than fabricating synthetic state.

mod antigravity;
mod claude_code;
mod codex;
mod grok_acp;

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use graphql_orm_ai::{
    AiError, AiHarnessCapabilitiesView, AiHarnessCredentialOwner, AiHarnessInstallOrigin,
    AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan, AiQuotaUnavailableReason,
    MAX_AI_HARNESS_DISPLAY_BYTES,
};
use serde_json::Value;

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{DriverAccountProbe, DriverDiscoveryProbe, ReviewedCliCommands};
use crate::process::{
    AiHarnessCommandRequest, AiHarnessCommandRunner, compute_profile_credential_fingerprint,
    detect_install_origin, is_control_or_format, read_bounded_profile_file,
    verify_executable_on_disk,
};

pub use antigravity::{ANTIGRAVITY_REVIEWED_COMMANDS, AntigravityHarnessDriver};
pub use claude_code::{CLAUDE_CODE_REVIEWED_COMMANDS, ClaudeCodeHarnessDriver};
pub use codex::{CODEX_REVIEWED_COMMANDS, CodexHarnessDriver};
pub use grok_acp::{GROK_ACP_REVIEWED_COMMANDS, GrokAcpHarnessDriver};

/// Returns the current Unix timestamp in seconds (clamped to non-negative).
pub(crate) fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or(0)
}

/// Builds a minimal isolated environment for a local harness status/logout
/// subprocess.
///
/// Starts from any host variables explicitly named in
/// `config.environment_allowlist` (empty by default so no ambient host
/// variables are inherited), then enforces `NO_COLOR=1`, `CI=1`, and the
/// driver's own `profile_env_key` (setting it to `profile_dir` when configured
/// or stripping it when `profile_dir` is `None`) so allowlisted host variables
/// can never overwrite or redirect driver isolation variables. Deliberately
/// does **not** override `HOME` so subprocesses are not redirected into using
/// `profile_dir` as a generic home directory.
pub(crate) fn isolated_env(
    profile_env_key: &str,
    config: &AiHarnessInstanceConfig,
) -> Result<BTreeMap<String, String>, AiError> {
    let ambient = config.environment_allowlist.collect_process_environment()?;
    Ok(isolated_env_from_map(
        profile_env_key,
        config.profile_dir.as_deref(),
        ambient,
    ))
}

fn isolated_env_from_map(
    profile_env_key: &str,
    profile_dir: Option<&std::path::Path>,
    mut env: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    env.retain(|key, _| {
        !key.eq_ignore_ascii_case("NO_COLOR")
            && !key.eq_ignore_ascii_case("CI")
            && !key.eq_ignore_ascii_case(profile_env_key)
    });
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env.insert("CI".to_owned(), "1".to_owned());
    if let Some(profile_dir) = profile_dir {
        env.insert(
            profile_env_key.to_owned(),
            profile_dir.to_string_lossy().into_owned(),
        );
    }
    env
}

#[cfg(unix)]
const MISE_UPDATER_MINIMAL_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
#[cfg(not(unix))]
const MISE_UPDATER_MINIMAL_PATH: &str = r"C:\Windows\System32;C:\Windows";

fn is_updater_blocked_env_key(key: &str, registered_profile_env_keys: &[&str]) -> bool {
    if key.eq_ignore_ascii_case("HOME")
        || registered_profile_env_keys
            .iter()
            .any(|profile_key| key.eq_ignore_ascii_case(profile_key))
    {
        return true;
    }
    let upper = key.to_ascii_uppercase();
    (upper.starts_with("XDG_") && upper.ends_with("_HOME")) || upper.starts_with("MISE_")
}

/// Builds a minimal environment for reviewed updater subprocesses without
/// setting `profile_env_key` or `HOME`.
///
/// Starts from host variables explicitly named in
/// `config.environment_allowlist` (empty by default), strips `HOME`, every
/// registered driver's `profile_env_key`, `XDG_*_HOME`, and `MISE_*` so
/// native self-updaters and `mise upgrade` cannot be redirected, and enforces
/// `NO_COLOR=1`, `CI=1`, and (for [`AiHarnessInstallOrigin::Mise`] installs) an
/// explicit minimal system `PATH`.
pub(crate) fn updater_env(
    install_origin: AiHarnessInstallOrigin,
    config: &AiHarnessInstanceConfig,
    registered_profile_env_keys: &[&str],
) -> Result<BTreeMap<String, String>, AiError> {
    let ambient = config.environment_allowlist.collect_process_environment()?;
    Ok(updater_env_from_map(
        install_origin,
        registered_profile_env_keys,
        ambient,
    ))
}

fn updater_env_from_map(
    install_origin: AiHarnessInstallOrigin,
    registered_profile_env_keys: &[&str],
    mut env: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    env.retain(|key, _| {
        !is_updater_blocked_env_key(key, registered_profile_env_keys)
            && !key.eq_ignore_ascii_case("NO_COLOR")
            && !key.eq_ignore_ascii_case("CI")
            && !(install_origin == AiHarnessInstallOrigin::Mise && key.eq_ignore_ascii_case("PATH"))
    });
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    env.insert("CI".to_owned(), "1".to_owned());
    if install_origin == AiHarnessInstallOrigin::Mise {
        env.insert("PATH".to_owned(), MISE_UPDATER_MINIMAL_PATH.to_owned());
    }
    env
}

/// Probes an instance's executable on disk, classifies its install origin, and
/// invokes the driver's verified `--version` argv in an isolated empty working
/// directory.
pub(crate) async fn probe_cli_discovery(
    config: &AiHarnessInstanceConfig,
    profile_env_key: &str,
    commands: ReviewedCliCommands,
    mise_tool: Option<&str>,
    supports_account_status: bool,
    runner: &dyn AiHarnessCommandRunner,
    limits: &AiHarnessCommandLimits,
) -> Result<DriverDiscoveryProbe, AiError> {
    config.validate()?;
    let base_caps = |supports_auto_update: bool| AiHarnessCapabilitiesView {
        supports_model_catalog: false,
        supports_update_check: true,
        supports_auto_update,
        supports_account_status,
        supports_interactive_login: false,
        supports_quota_probe: false,
        supports_local_execution: config.supports_local_execution,
    };

    let Some(executable_path) = &config.executable_path else {
        return Ok(DriverDiscoveryProbe {
            installed: false,
            observed_version: None,
            install_origin: config
                .install_origin_override
                .unwrap_or(AiHarnessInstallOrigin::Unknown),
            capabilities: base_caps(false),
        });
    };

    if verify_executable_on_disk(executable_path, false).is_err() {
        return Ok(DriverDiscoveryProbe {
            installed: false,
            observed_version: None,
            install_origin: config
                .install_origin_override
                .unwrap_or(AiHarnessInstallOrigin::Unknown),
            capabilities: base_caps(false),
        });
    }

    let install_origin = detect_install_origin(executable_path, config.install_origin_override);
    let request = AiHarnessCommandRequest {
        executable: executable_path.clone(),
        args: commands
            .version
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect(),
        env: isolated_env(profile_env_key, config)?,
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

    let has_verified_updater =
        build_verified_update_plan(config, install_origin, commands, mise_tool)
            .ok()
            .flatten()
            .is_some();
    let supports_auto_update = config.enabled
        && config.allow_auto_update
        && install_origin.allows_reviewed_auto_update()
        && has_verified_updater;

    Ok(DriverDiscoveryProbe {
        installed: true,
        observed_version,
        install_origin,
        capabilities: base_caps(supports_auto_update),
    })
}

/// Extracts a clean, bounded version token from CLI `--version` output.
pub(crate) fn parse_version_token(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;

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

/// Builds a reviewed fixed-argv [`AiHarnessUpdateArgvPlan`] only for verified
/// `NativeInstaller` (when `commands.native_update` is `Some`) or `Mise` (when
/// `mise_tool` is `Some` and `updater_executable_path` is configured).
///
/// `Npm` installs intentionally return `Ok(None)` (manual-only) because
/// standard `npm` installations expose `npm` as a symlink to `npm-cli.js`,
/// which conflicts with non-symlink executable verification and strict basename
/// allowlists.
pub(crate) fn build_verified_update_plan(
    config: &AiHarnessInstanceConfig,
    install_origin: AiHarnessInstallOrigin,
    commands: ReviewedCliCommands,
    mise_tool: Option<&str>,
) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
    if !install_origin.allows_reviewed_auto_update() {
        return Ok(None);
    }
    match install_origin {
        AiHarnessInstallOrigin::NativeInstaller => {
            let (Some(native_args), Some(executable)) =
                (commands.native_update, config.executable_path.as_deref())
            else {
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
        AiHarnessInstallOrigin::Mise => {
            let (Some(tool), Some(updater)) =
                (mise_tool, config.updater_executable_path.as_deref())
            else {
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
                vec!["upgrade".to_owned(), tool.to_owned()],
            )?;
            Ok(Some(plan))
        }
        // Npm and all non-updatable origins remain manual-only.
        _ => Ok(None),
    }
}

/// Strictly read-only inspection of an isolated profile directory for redacted
/// account metadata and a non-secret 64-char hex SHA-256 `credential_fingerprint`.
///
/// Never writes, truncates, or returns raw tokens, API keys, refresh tokens,
/// or cookies.
pub(crate) fn probe_profile_account_readonly(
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

    let parsed: Option<Value> = serde_json::from_str(&raw_text).ok();
    let (account_label, plan_tier, has_credential_material) = match parsed.as_ref() {
        Some(value) => (
            extract_redacted_label(value),
            extract_redacted_plan(value),
            json_contains_credential_evidence(value),
        ),
        None => (None, None, !raw_text.trim().is_empty()),
    };

    let signed_in = has_credential_material || fingerprint.is_some();

    Ok(DriverAccountProbe {
        signed_in,
        account_label,
        plan_tier,
        credential_owner: if signed_in {
            if config.credential_owner == AiHarnessCredentialOwner::None {
                AiHarnessCredentialOwner::HarnessProfileDir
            } else {
                config.credential_owner
            }
        } else {
            AiHarnessCredentialOwner::None
        },
        credential_fingerprint: fingerprint,
    })
}

fn extract_redacted_label(value: &Value) -> Option<String> {
    for candidate in [
        value.get("account_label").and_then(Value::as_str),
        value.get("email").and_then(Value::as_str),
        value
            .get("account")
            .and_then(|acct| acct.get("email"))
            .and_then(Value::as_str),
        value
            .get("oauthAccount")
            .and_then(|acct| acct.get("emailAddress"))
            .and_then(Value::as_str),
    ] {
        if let Some(clean) = candidate.and_then(sanitize_display_label) {
            return Some(clean);
        }
    }
    None
}

fn extract_redacted_plan(value: &Value) -> Option<String> {
    for candidate in [
        value.get("plan_tier").and_then(Value::as_str),
        value.get("plan").and_then(Value::as_str),
        value.get("subscriptionType").and_then(Value::as_str),
        value
            .get("claudeAiOauth")
            .and_then(|oauth| oauth.get("subscriptionType"))
            .and_then(Value::as_str),
    ] {
        if let Some(clean) = candidate.and_then(sanitize_display_label) {
            return Some(clean);
        }
    }
    None
}

fn json_contains_credential_evidence(value: &Value) -> bool {
    let non_empty_str = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    non_empty_str(value.get("OPENAI_API_KEY"))
        || non_empty_str(value.get("access_token"))
        || non_empty_str(value.get("refresh_token"))
        || non_empty_str(value.get("api_key"))
        || value.get("tokens").is_some_and(|tokens| {
            non_empty_str(tokens.get("access_token"))
                || non_empty_str(tokens.get("refresh_token"))
                || non_empty_str(tokens.get("id_token"))
        })
        || value.get("claudeAiOauth").is_some_and(|oauth| {
            non_empty_str(oauth.get("accessToken")) || non_empty_str(oauth.get("refreshToken"))
        })
}

pub(crate) fn sanitize_display_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || trimmed.chars().any(is_control_or_format)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Delegates sign-out exclusively to the vendor CLI's verified logout
/// subcommand. Refuses fail-closed if the driver has no verified logout
/// subcommand or no verified executable on disk; never manually deletes or
/// truncates vendor credential files.
pub(crate) async fn run_vendor_logout(
    config: &AiHarnessInstanceConfig,
    profile_env_key: &str,
    commands: ReviewedCliCommands,
    runner: &dyn AiHarnessCommandRunner,
    limits: &AiHarnessCommandLimits,
) -> Result<(), AiError> {
    let Some(logout_args) = commands.logout else {
        return Err(AiError::InvalidConfiguration(
            "sign-out is unsupported for this local harness driver".to_owned(),
        ));
    };
    let Some(executable) = config.executable_path.as_deref() else {
        return Err(AiError::InvalidConfiguration(
            "sign-out requires a configured installed vendor CLI executable".to_owned(),
        ));
    };
    verify_executable_on_disk(executable, false)?;

    let request = AiHarnessCommandRequest {
        executable: executable.to_path_buf(),
        args: logout_args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: isolated_env(profile_env_key, config)?,
        current_dir: None,
        timeout: limits.probe_timeout,
        maximum_stdout_bytes: limits.maximum_stdout_bytes,
        maximum_stderr_bytes: limits.maximum_stderr_bytes,
    };
    let output = runner.run(request).await?;
    if !output.success {
        return Err(AiError::ProviderFailed);
    }
    Ok(())
}

/// Builds an honest `Unsupported` quota snapshot with zero windows and zero
/// subprocess invocations.
pub(crate) fn unsupported_quota_snapshot(
    config: &AiHarnessInstanceConfig,
    account: &DriverAccountProbe,
    checked_at: i64,
) -> AiHarnessQuotaSnapshot {
    AiHarnessQuotaSnapshot {
        instance_id: config.instance_id.as_str().to_owned(),
        driver_kind: config.driver_kind.as_str().to_owned(),
        checked_at,
        credential_fingerprint: account.credential_fingerprint.clone(),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: Some(AiQuotaUnavailableReason::Unsupported),
        reset_credits: None,
        windows: Vec::new(),
    }
}

/// Returns the fail-closed unsupported error for unimplemented interactive
/// sign-in flows.
pub(crate) fn unsupported_interactive_auth_error(driver_name: &str) -> AiError {
    AiError::InvalidConfiguration(format!(
        "interactive sign-in is unsupported for the `{driver_name}` local CLI driver; sign in with the vendor CLI directly"
    ))
}

/// Returns the fail-closed unsupported error for unimplemented live model
/// catalog probing.
pub(crate) fn unsupported_model_catalog_error(driver_name: &str) -> AiError {
    AiError::InvalidConfiguration(format!(
        "live model catalog probing is unsupported for the `{driver_name}` local CLI driver"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::LocalHarnessDriverRegistry;
    use graphql_orm_ai::{AiHarnessDriverKind, AiHarnessInstanceId};
    use std::path::Path;

    #[test]
    fn isolated_env_strips_profile_env_key_when_profile_dir_is_none() {
        let ambient = BTreeMap::from([
            ("CODEX_HOME".to_owned(), "/tmp/host-redirect".to_owned()),
            ("codex_home".to_owned(), "/tmp/lower-redirect".to_owned()),
            ("NO_COLOR".to_owned(), "0".to_owned()),
            ("CI".to_owned(), "0".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ]);
        let without_profile = isolated_env_from_map("CODEX_HOME", None, ambient.clone());
        assert!(!without_profile.contains_key("CODEX_HOME"));
        assert!(!without_profile.contains_key("codex_home"));
        assert_eq!(
            without_profile.get("NO_COLOR").map(String::as_str),
            Some("1")
        );
        assert_eq!(without_profile.get("CI").map(String::as_str), Some("1"));
        assert_eq!(
            without_profile.get("LANG").map(String::as_str),
            Some("C.UTF-8")
        );

        let with_profile =
            isolated_env_from_map("CODEX_HOME", Some(Path::new("/isolated/codex")), ambient);
        assert_eq!(
            with_profile.get("CODEX_HOME").map(String::as_str),
            Some("/isolated/codex")
        );
        assert!(!with_profile.contains_key("codex_home"));

        // End-to-end check against real process env when profile_dir is None:
        // even if the host allowlists the driver's profile_env_key, isolated_env
        // strips it.
        if let Some((host_key, _)) = std::env::vars_os().find_map(|(k, v)| {
            let k = k.into_string().ok()?;
            let v = v.into_string().ok()?;
            if !k.eq_ignore_ascii_case("NO_COLOR")
                && !k.eq_ignore_ascii_case("CI")
                && !v.is_empty()
                && graphql_orm_ai::validate_harness_environment_entry(&k, &v).is_ok()
            {
                Some((k, v))
            } else {
                None
            }
        }) {
            let config = AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("isolated-strip-test").expect("id"),
                AiHarnessDriverKind::codex(),
                "Isolated Strip Test",
            )
            .expect("config")
            .with_environment_allowlist([host_key.as_str()])
            .expect("allowlist");
            let env = isolated_env(&host_key, &config).expect("isolated env");
            assert!(
                !env.contains_key(&host_key),
                "isolated_env must strip profile_env_key `{host_key}` when profile_dir is None"
            );
        }
    }

    #[test]
    fn updater_env_preserves_isolation_and_forwards_only_safe_allowlisted_vars() {
        let registry = LocalHarnessDriverRegistry::with_builtin_drivers();
        let blocked_profile_keys = registry.profile_env_keys();

        let host_var = std::env::vars_os().find_map(|(k, v)| {
            let k = k.into_string().ok()?;
            let v = v.into_string().ok()?;
            if !is_updater_blocked_env_key(&k, &blocked_profile_keys)
                && !k.eq_ignore_ascii_case("NO_COLOR")
                && !k.eq_ignore_ascii_case("CI")
                && !k.eq_ignore_ascii_case("PATH")
                && !v.is_empty()
                && graphql_orm_ai::validate_harness_environment_entry(&k, &v).is_ok()
            {
                Some((k, v))
            } else {
                None
            }
        });

        let mut names = vec![
            "HOME".to_owned(),
            "CODEX_HOME".to_owned(),
            "NO_COLOR".to_owned(),
        ];
        if let Some((ref key, _)) = host_var {
            names.push(key.clone());
        }
        let config = AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new("updater-env-test").expect("id"),
            AiHarnessDriverKind::codex(),
            "Updater Env Test",
        )
        .expect("config")
        .with_environment_allowlist(names)
        .expect("allowlist");

        let env = updater_env(AiHarnessInstallOrigin::Mise, &config, &blocked_profile_keys)
            .expect("updater env");
        assert_eq!(env.get("NO_COLOR").map(String::as_str), Some("1"));
        assert_eq!(env.get("CI").map(String::as_str), Some("1"));
        assert_eq!(
            env.get("PATH").map(String::as_str),
            Some(MISE_UPDATER_MINIMAL_PATH)
        );
        assert!(!env.contains_key("HOME"));
        assert!(!env.contains_key("CODEX_HOME"));
        if let Some((key, val)) = host_var {
            assert_eq!(env.get(&key), Some(&val));
        }
    }

    #[test]
    fn updater_env_strips_all_registered_driver_profile_keys_xdg_home_and_mise_vars() {
        let registry = LocalHarnessDriverRegistry::with_builtin_drivers();
        let mut profile_keys = registry.profile_env_keys();
        assert!(
            profile_keys.len() >= 4,
            "builtin registry must expose every driver's profile_env_key"
        );
        // Also prove dynamically registered custom drivers are covered.
        profile_keys.push("CUSTOM_DRIVER_HOME");

        let mut ambient = BTreeMap::from([
            ("HOME".to_owned(), "/tmp/host-home".to_owned()),
            ("XDG_CONFIG_HOME".to_owned(), "/tmp/xdg-config".to_owned()),
            ("XDG_DATA_HOME".to_owned(), "/tmp/xdg-data".to_owned()),
            ("XDG_CACHE_HOME".to_owned(), "/tmp/xdg-cache".to_owned()),
            ("XDG_STATE_HOME".to_owned(), "/tmp/xdg-state".to_owned()),
            ("xdg_config_home".to_owned(), "/tmp/xdg-lower".to_owned()),
            ("MISE_DATA_DIR".to_owned(), "/tmp/mise-data".to_owned()),
            ("MISE_CONFIG_DIR".to_owned(), "/tmp/mise-config".to_owned()),
            ("MISE_SHIMS_DIR".to_owned(), "/tmp/mise-shims".to_owned()),
            ("mise_cache_dir".to_owned(), "/tmp/mise-lower".to_owned()),
            ("PATH".to_owned(), "/tmp/attacker-bin".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            (
                "HTTPS_PROXY".to_owned(),
                "http://proxy.internal:8080".to_owned(),
            ),
        ]);
        for key in &profile_keys {
            ambient.insert((*key).to_owned(), "/tmp/profile-redirect".to_owned());
        }

        let mise_env =
            updater_env_from_map(AiHarnessInstallOrigin::Mise, &profile_keys, ambient.clone());
        for blocked in [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "xdg_config_home",
            "MISE_DATA_DIR",
            "MISE_CONFIG_DIR",
            "MISE_SHIMS_DIR",
            "mise_cache_dir",
            "CUSTOM_DRIVER_HOME",
        ]
        .into_iter()
        .chain(profile_keys.iter().copied())
        {
            assert!(
                !mise_env.contains_key(blocked),
                "updater_env must strip `{blocked}`: {mise_env:?}"
            );
        }
        assert_eq!(mise_env.get("NO_COLOR").map(String::as_str), Some("1"));
        assert_eq!(mise_env.get("CI").map(String::as_str), Some("1"));
        assert_eq!(
            mise_env.get("PATH").map(String::as_str),
            Some(MISE_UPDATER_MINIMAL_PATH)
        );
        assert_eq!(mise_env.get("LANG").map(String::as_str), Some("C.UTF-8"));
        assert_eq!(
            mise_env.get("HTTPS_PROXY").map(String::as_str),
            Some("http://proxy.internal:8080")
        );

        let native_env = updater_env_from_map(
            AiHarnessInstallOrigin::NativeInstaller,
            &profile_keys,
            ambient,
        );
        assert!(!native_env.contains_key("XDG_CONFIG_HOME"));
        assert!(!native_env.contains_key("MISE_DATA_DIR"));
        assert!(!native_env.contains_key("HOME"));
        for key in &profile_keys {
            assert!(!native_env.contains_key(*key));
        }
    }
}
