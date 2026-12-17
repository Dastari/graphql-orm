//! Configuration and execution-limit types for local AI harness instances.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use graphql_orm_ai::{
    AiError, AiHarnessCredentialOwner, AiHarnessDriverKind, AiHarnessEnvironmentAllowlist,
    AiHarnessInstallOrigin, AiHarnessInstanceId, AiHarnessUsageAccess,
    MAX_AI_HARNESS_COMMAND_BYTES, MAX_AI_HARNESS_DISPLAY_BYTES,
};

use crate::process::is_control_or_format;

/// Minimum timeout accepted for lightweight harness probes.
pub const MIN_HARNESS_PROBE_TIMEOUT: Duration = Duration::from_millis(100);
/// Maximum timeout accepted for lightweight harness probes.
pub const MAX_HARNESS_PROBE_TIMEOUT: Duration = Duration::from_secs(120);
/// Minimum timeout accepted for reviewed self-update commands.
pub const MIN_HARNESS_UPDATE_TIMEOUT: Duration = Duration::from_secs(1);
/// Maximum timeout accepted for reviewed self-update commands.
pub const MAX_HARNESS_UPDATE_TIMEOUT: Duration = Duration::from_secs(900);
/// Maximum stdout ceiling accepted for harness subprocesses (1 MiB).
pub const MAX_HARNESS_STDOUT_BYTES: usize = 1024 * 1024;
/// Maximum stderr ceiling accepted for harness subprocesses (256 KiB).
pub const MAX_HARNESS_STDERR_BYTES: usize = 256 * 1024;
/// Maximum binary size hashed during post-update SHA-256 verification (2 GiB).
pub const MAX_HARNESS_BINARY_HASH_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Bounded execution and I/O limits for local harness subprocesses and file
/// checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiHarnessCommandLimits {
    /// Timeout for version and read-only status probes.
    pub probe_timeout: Duration,
    /// Timeout for reviewed fixed-argv updater execution.
    pub update_timeout: Duration,
    /// Maximum UTF-8 bytes captured from subprocess stdout.
    pub maximum_stdout_bytes: usize,
    /// Maximum UTF-8 bytes captured from subprocess stderr.
    pub maximum_stderr_bytes: usize,
    /// Maximum executable file size read during SHA-256 verification.
    pub maximum_binary_hash_bytes: u64,
    /// Maximum metadata file size read from isolated harness profile dirs.
    pub maximum_profile_file_bytes: u64,
}

impl Default for AiHarnessCommandLimits {
    fn default() -> Self {
        Self {
            probe_timeout: Duration::from_secs(10),
            update_timeout: Duration::from_secs(120),
            maximum_stdout_bytes: 64 * 1024,
            maximum_stderr_bytes: 16 * 1024,
            maximum_binary_hash_bytes: 512 * 1024 * 1024,
            maximum_profile_file_bytes: 256 * 1024,
        }
    }
}

impl AiHarnessCommandLimits {
    /// Validates that all timeouts and byte limits fall within safe ceilings.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any timeout or byte limit
    /// is zero or exceeds its safety ceiling.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.probe_timeout < MIN_HARNESS_PROBE_TIMEOUT
            || self.probe_timeout > MAX_HARNESS_PROBE_TIMEOUT
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness probe_timeout is outside allowed bounds".to_owned(),
            ));
        }
        if self.update_timeout < MIN_HARNESS_UPDATE_TIMEOUT
            || self.update_timeout > MAX_HARNESS_UPDATE_TIMEOUT
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness update_timeout is outside allowed bounds".to_owned(),
            ));
        }
        if self.maximum_stdout_bytes < 1024 || self.maximum_stdout_bytes > MAX_HARNESS_STDOUT_BYTES
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness maximum_stdout_bytes is outside allowed bounds".to_owned(),
            ));
        }
        if self.maximum_stderr_bytes < 1024 || self.maximum_stderr_bytes > MAX_HARNESS_STDERR_BYTES
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness maximum_stderr_bytes is outside allowed bounds".to_owned(),
            ));
        }
        if self.maximum_binary_hash_bytes < 1024
            || self.maximum_binary_hash_bytes > MAX_HARNESS_BINARY_HASH_BYTES
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness maximum_binary_hash_bytes is outside allowed bounds".to_owned(),
            ));
        }
        if self.maximum_profile_file_bytes < 1024
            || self.maximum_profile_file_bytes > 4 * 1024 * 1024
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness maximum_profile_file_bytes is outside allowed bounds".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Host configuration for one isolated local AI harness instance.
///
/// Distinct instances of the same [`AiHarnessDriverKind`] carry separate
/// isolated `profile_dir` paths, separate external credential custody, and
/// independent [`AiHarnessUsageAccess`] consent states.
///
/// Configuring an instance here enables control-plane discovery/management
/// only; it never authorizes model execution, data egress, or application tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiHarnessInstanceConfig {
    /// Stable isolated instance identifier.
    pub instance_id: AiHarnessInstanceId,
    /// Harness driver family handled by [`crate::LocalHarnessDriverRegistry`].
    pub driver_kind: AiHarnessDriverKind,
    /// Administrative display label shown in control-plane views.
    pub display_name: String,
    /// Whether this instance is administratively enabled.
    pub enabled: bool,
    /// Explicit absolute path to the harness executable on disk, if installed.
    pub executable_path: Option<PathBuf>,
    /// Explicit absolute path to a verified `mise` updater binary for
    /// [`AiHarnessInstallOrigin::Mise`] installs.
    pub updater_executable_path: Option<PathBuf>,
    /// Isolated per-instance profile/config directory (for example `CODEX_HOME`,
    /// `CLAUDE_CONFIG_DIR`, or `GROK_HOME`).
    ///
    /// Effectively required for multi-instance isolation: without `profile_dir`,
    /// vendor CLI subcommands such as `codex login status`, `claude auth status
    /// --json`, or `sign_out` fall back to the OS service user's default home
    /// directory. This crate inspects files under `profile_dir` read-only and
    /// never writes or truncates vendor credential files directly (note that
    /// vendor CLI probes such as `claude auth status --json` may still maintain
    /// their own `.claude.json` or `backups/` files inside `CLAUDE_CONFIG_DIR`).
    pub profile_dir: Option<PathBuf>,
    /// External credential custody owner reported in account status views.
    pub credential_owner: AiHarnessCredentialOwner,
    /// Initial per-instance consent governing local usage/quota probing.
    ///
    /// Defaults to [`AiHarnessUsageAccess::Unset`] (fail-closed).
    pub initial_usage_access: AiHarnessUsageAccess,
    /// Whether admin-triggered reviewed auto-updates are enabled for this
    /// instance when its install origin is verified as self-updatable and its
    /// driver declares a verified update command.
    ///
    /// Defaults to `false` (fail-closed).
    pub allow_auto_update: bool,
    /// Informational flag indicating whether this instance is paired with a
    /// separately registered deployment-local execution adapter. Grants no
    /// execution authority on its own.
    pub supports_local_execution: bool,
    /// Optional explicit install-origin override (for example
    /// [`AiHarnessInstallOrigin::ContainerImmutable`] inside containers).
    pub install_origin_override: Option<AiHarnessInstallOrigin>,
    /// Optional host-supplied latest known upstream version for deterministic
    /// update advisories without outbound network calls.
    pub latest_known_version: Option<String>,
    /// Host-bound absolute directory containing local JSONL session transcripts
    /// for this instance (used only when the `local-transcript-scan` feature is
    /// enabled and consent is [`AiHarnessUsageAccess::Allowed`]).
    ///
    /// Never accepted from caller/request parameters at scan time.
    pub transcript_root: Option<PathBuf>,
    /// Host-bound local-owner subject attributed to external CLI transcript
    /// records (required when `transcript_root` is set so usage is attributed
    /// to the instance's owner rather than the admin triggering the scan).
    pub transcript_owner_subject: Option<String>,
    /// Explicit allowlist of host environment-variable names permitted to be
    /// forwarded from the host process into local harness subprocesses after
    /// `Command::env_clear()`.
    ///
    /// Empty by default (deny-all): child processes never inherit the ambient
    /// host environment unless variables are explicitly named here.
    pub environment_allowlist: AiHarnessEnvironmentAllowlist,
}

impl AiHarnessInstanceConfig {
    /// Creates a new fail-closed harness instance configuration.
    ///
    /// Auto-update, local execution advertisement, transcript scanning, and
    /// usage access all start disabled/[`AiHarnessUsageAccess::Unset`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `display_name` is empty, exceeds
    /// [`MAX_AI_HARNESS_DISPLAY_BYTES`], or contains control/format characters.
    pub fn new(
        instance_id: AiHarnessInstanceId,
        driver_kind: AiHarnessDriverKind,
        display_name: impl Into<String>,
    ) -> Result<Self, AiError> {
        let display_name = display_name.into();
        validate_display_string(&display_name, "display name")?;
        Ok(Self {
            instance_id,
            driver_kind,
            display_name,
            enabled: true,
            executable_path: None,
            updater_executable_path: None,
            profile_dir: None,
            credential_owner: AiHarnessCredentialOwner::None,
            initial_usage_access: AiHarnessUsageAccess::Unset,
            allow_auto_update: false,
            supports_local_execution: false,
            install_origin_override: None,
            latest_known_version: None,
            transcript_root: None,
            transcript_owner_subject: None,
            environment_allowlist: AiHarnessEnvironmentAllowlist::empty(),
        })
    }

    /// Sets whether this instance is administratively enabled.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Sets the explicit absolute path to the harness executable.
    pub fn with_executable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable_path = Some(path.into());
        self
    }

    /// Sets the explicit absolute path to a verified `mise` updater executable.
    pub fn with_updater_executable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.updater_executable_path = Some(path.into());
        self
    }

    /// Sets the isolated per-instance profile directory and defaults
    /// `credential_owner` to [`AiHarnessCredentialOwner::HarnessProfileDir`]
    /// when currently [`AiHarnessCredentialOwner::None`].
    pub fn with_profile_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.profile_dir = Some(path.into());
        if self.credential_owner == AiHarnessCredentialOwner::None {
            self.credential_owner = AiHarnessCredentialOwner::HarnessProfileDir;
        }
        self
    }

    /// Sets the external credential custody owner.
    pub fn with_credential_owner(mut self, owner: AiHarnessCredentialOwner) -> Self {
        self.credential_owner = owner;
        self
    }

    /// Sets the initial [`AiHarnessUsageAccess`] consent state.
    pub fn with_usage_access(mut self, usage_access: AiHarnessUsageAccess) -> Self {
        self.initial_usage_access = usage_access;
        self
    }

    /// Enables or disables reviewed admin-triggered auto-updates for verified
    /// self-updatable origins.
    pub fn with_auto_update(mut self, allow_auto_update: bool) -> Self {
        self.allow_auto_update = allow_auto_update;
        self
    }

    /// Sets the informational `supports_local_execution` discovery capability.
    pub fn with_supports_local_execution(mut self, supports_local_execution: bool) -> Self {
        self.supports_local_execution = supports_local_execution;
        self
    }

    /// Overrides install-origin classification (for example to enforce
    /// [`AiHarnessInstallOrigin::ContainerImmutable`]).
    pub fn with_install_origin_override(mut self, origin: AiHarnessInstallOrigin) -> Self {
        self.install_origin_override = Some(origin);
        self
    }

    /// Supplies a host-known latest upstream version for update advisories.
    pub fn with_latest_known_version(mut self, version: impl Into<String>) -> Self {
        self.latest_known_version = Some(version.into());
        self
    }

    /// Binds a host-configured local transcript directory and the local owner
    /// principal subject to attribute external CLI sessions to.
    pub fn with_transcript_root(
        mut self,
        root: impl Into<PathBuf>,
        owner_subject: impl Into<String>,
    ) -> Self {
        self.transcript_root = Some(root.into());
        self.transcript_owner_subject = Some(owner_subject.into());
        self
    }

    /// Opts this instance in to forwarding only the explicitly named host
    /// environment variables into local harness subprocesses after
    /// `Command::env_clear()`.
    ///
    /// Empty by default (deny-all). Driver-owned isolation variables
    /// (`NO_COLOR`, `CI`, the instance's profile-directory variable, and the
    /// minimal `PATH` for `Mise` updaters) always take precedence over host
    /// allowlist entries, and reviewed updater runs never forward `HOME` or
    /// harness profile-directory variables.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any variable name fails
    /// [`graphql_orm_ai::validate_harness_environment_variable_name`] or when
    /// the allowlist exceeds
    /// [`graphql_orm_ai::MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES`].
    pub fn with_environment_allowlist<I, S>(mut self, names: I) -> Result<Self, AiError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.environment_allowlist = AiHarnessEnvironmentAllowlist::new(names)?;
        Ok(self)
    }

    /// Validates all configured paths and display strings.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] or [`AiError::InvalidInput`]
    /// when any configured path is relative, contains `.`/`..` segments or
    /// control/format/line-separator characters, when `transcript_root` and
    /// `transcript_owner_subject` are only half-configured, or when display
    /// strings violate bounds.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_display_string(&self.display_name, "display name")?;
        if let Some(version) = &self.latest_known_version {
            validate_display_string(version, "latest known version")?;
        }
        if let Some(path) = &self.executable_path {
            validate_clean_absolute_path(path, "executable_path")?;
        }
        if let Some(path) = &self.updater_executable_path {
            validate_clean_absolute_path(path, "updater_executable_path")?;
        }
        if let Some(path) = &self.profile_dir {
            validate_clean_absolute_path(path, "profile_dir")?;
        }
        match (&self.transcript_root, &self.transcript_owner_subject) {
            (Some(root), Some(owner)) => {
                validate_clean_absolute_path(root, "transcript_root")?;
                validate_display_string(owner, "transcript_owner_subject")?;
            }
            (None, None) => {}
            _ => {
                return Err(AiError::InvalidConfiguration(
                    "transcript_root and transcript_owner_subject must be configured together"
                        .to_owned(),
                ));
            }
        }
        if self.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            if self.profile_dir.is_some() {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow custom profile_dir or alternate home overrides"
                        .to_owned(),
                ));
            }
            if self.credential_owner != AiHarnessCredentialOwner::None {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow shared or host-inspected credential custody"
                        .to_owned(),
                ));
            }
            if self.updater_executable_path.is_some() {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow updater_executable_path".to_owned(),
                ));
            }
            if self.transcript_root.is_some() || self.transcript_owner_subject.is_some() {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow local transcript scanning".to_owned(),
                ));
            }
            if !self.environment_allowlist.is_empty() {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow custom environment forwarding".to_owned(),
                ));
            }
            if self.allow_auto_update {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow automated updates".to_owned(),
                ));
            }
            if self.initial_usage_access.is_allowed() {
                return Err(AiError::InvalidConfiguration(
                    "antigravity does not allow quota or usage-access probing".to_owned(),
                ));
            }
        } else {
            if crate::driver::is_reserved_antigravity_driver_kind(&self.driver_kind) {
                return Err(AiError::InvalidConfiguration(
                    "cannot configure reserved antigravity driver kind alias".to_owned(),
                ));
            }
            if self
                .executable_path
                .as_deref()
                .is_some_and(is_reserved_antigravity_executable_path)
            {
                return Err(AiError::InvalidConfiguration(
                    "non-antigravity harness cannot alias a reserved antigravity executable"
                        .to_owned(),
                ));
            }
            if self
                .updater_executable_path
                .as_deref()
                .is_some_and(is_reserved_antigravity_executable_path)
            {
                return Err(AiError::InvalidConfiguration(
                    "non-antigravity updater cannot alias a reserved antigravity executable"
                        .to_owned(),
                ));
            }
            if self
                .environment_allowlist
                .iter()
                .any(|name| name.to_ascii_uppercase().starts_with("ANTIGRAVITY_"))
            {
                return Err(AiError::InvalidConfiguration(
                    "non-antigravity harness cannot forward reserved ANTIGRAVITY_* environment variables"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// Returns `true` when `path`'s basename aliases a reserved Antigravity
/// executable (`antigravity`, `antigravity-acp`, or `agy`, case-insensitively
/// with common executable suffixes stripped).
pub(crate) fn is_reserved_antigravity_executable_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let lower = file_name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .or_else(|| lower.strip_suffix(".bat"))
        .or_else(|| lower.strip_suffix(".sh"))
        .or_else(|| lower.strip_suffix(".com"))
        .unwrap_or(&lower);
    matches!(stem, "antigravity" | "antigravity-acp" | "agy")
}

/// Validates a bounded, single-line display string with no control/format or
/// Unicode line/paragraph separator characters.
pub(crate) fn validate_display_string(value: &str, field: &str) -> Result<(), AiError> {
    if value.trim().is_empty()
        || value.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || value.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(format!("invalid AI harness {field}")));
    }
    Ok(())
}

/// Validates that a configured filesystem path is clean, absolute, UTF-8,
/// bounded, and free of `.`/`..` segments and control/format characters.
pub(crate) fn validate_clean_absolute_path(path: &Path, field: &str) -> Result<String, AiError> {
    let Some(raw) = path.to_str() else {
        return Err(AiError::InvalidConfiguration(format!(
            "AI harness {field} must be valid UTF-8"
        )));
    };
    if raw.is_empty()
        || raw.len() > MAX_AI_HARNESS_COMMAND_BYTES
        || raw.chars().any(is_control_or_format)
        || !path.is_absolute()
        || raw
            .split(['/', '\\'])
            .any(|segment| matches!(segment, "." | ".."))
        || !path.components().all(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
    {
        return Err(AiError::InvalidConfiguration(format!(
            "AI harness {field} must be a clean absolute path"
        )));
    }
    Ok(raw.to_owned())
}
