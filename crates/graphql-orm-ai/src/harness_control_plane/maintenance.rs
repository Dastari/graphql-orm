//! Harness maintenance, update advisory, and reviewed self-update contracts.

use std::path::{Component, Path};

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, SimpleObject};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::harness_text::is_invalid_command_character;
use crate::{AiError, AiScope, valid_sha256};

use super::{
    AiHarnessInstanceId, MAX_AI_HARNESS_COMMAND_BYTES, MAX_AI_HARNESS_UPDATE_ARGV,
    validate_display_text, validate_driver_kind, validate_instance_id,
    validate_optional_display_text, validate_timestamp,
};

/// Verified installation origin of one harness binary.
///
/// Only verified self-updatable origins ([`Self::NativeInstaller`],
/// [`Self::Npm`], [`Self::Mise`]) may advertise `can_auto_update = true` or
/// construct an [`AiHarnessUpdateArgvPlan`]. Wrapper scripts, OS package
/// managers, immutable container layers, and unknown origins remain strictly
/// `manual_command_display_only`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiHarnessInstallOrigin {
    /// Verified native self-installer with strict command-path validation.
    NativeInstaller,
    /// Verified `npm` installation.
    Npm,
    /// Verified `mise` tool installation.
    Mise,
    /// System/OS package manager (for example `apt`, `brew`, `pacman`, `nix`).
    SystemPackageManager,
    /// Wrapper or shim script; never auto-updated.
    WrapperScript,
    /// Immutable container image or read-only layer; never auto-updated.
    ContainerImmutable,
    /// Unverified or unrecognized installation origin; fail-closed manual only.
    Unknown,
}

impl AiHarnessInstallOrigin {
    /// Returns whether this install origin is eligible for a reviewed,
    /// fixed-argv auto-update plan.
    pub const fn allows_reviewed_auto_update(self) -> bool {
        matches!(self, Self::NativeInstaller | Self::Npm | Self::Mise)
    }
}

/// Shell interpreter basenames and stems refused as updater executables.
const FORBIDDEN_SHELL_STEMS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "ash",
    "mksh",
    "rbash",
    "cmd",
    "powershell",
    "pwsh",
];

/// Launcher, privilege-escalation, and scripting-interpreter stems refused as
/// updater executables (including suffixed variants such as `python3.12` or
/// `bash.real`).
const FORBIDDEN_LAUNCHER_OR_INTERPRETER_STEMS: &[&str] = &[
    "env",
    "busybox",
    "toybox",
    "sudo",
    "doas",
    "su",
    "runuser",
    "pkexec",
    "xargs",
    "find",
    "nohup",
    "timeout",
    "setsid",
    "chroot",
    "stdbuf",
    "nice",
    "ionice",
    "script",
    "exec",
    "ssh",
    "python",
    "perl",
    "ruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "php",
    "lua",
    "luajit",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "tclsh",
    "expect",
    "osascript",
    "wscript",
    "cscript",
    "mshta",
    "rundll32",
];

/// Validated fixed-argv update plan keyed by a verified
/// [`AiHarnessInstallOrigin`].
///
/// Constructed exclusively by reviewed host/driver code—never from user or
/// GraphQL input. Rejects non-updatable origins, relative paths, `.`/`..`
/// path segments, control and Unicode format characters, Unicode line and
/// paragraph separators, over-limit arguments,
/// shell interpreters (including suffixed names such as `bash.real`),
/// launchers (`env`, `busybox`, `toybox`, `sudo`, `doas`, `su`, etc.), and
/// scripting interpreters (`python*`, `perl*`, `ruby*`, `node*`, etc.). For
/// [`AiHarnessInstallOrigin::Npm`] and [`AiHarnessInstallOrigin::Mise`], the
/// executable basename is further restricted to the origin's exact allowlisted
/// updater binary (`npm`/`npm.exe` or `mise`/`mise.exe`).
///
/// This type validates argv shape and executable-name policy only; it does not
/// inspect the filesystem. Callers and Phase 3 executors remain responsible
/// for verifying on disk that the resolved path is a real, non-symlink,
/// non-world-writable executable, enforcing admin authorization and
/// single-flight locking via [`super::AiHarnessInstanceLockRegistry`],
/// spawning without a shell, and re-verifying version and binary SHA-256 after
/// completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiHarnessUpdateArgvPlan {
    install_origin: AiHarnessInstallOrigin,
    executable: String,
    args: Vec<String>,
}

impl AiHarnessUpdateArgvPlan {
    /// Validates and constructs one fixed-argv update plan.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when `install_origin` does
    /// not permit reviewed auto-updates, `executable` is not a clean absolute
    /// allowlisted/non-shell/non-launcher/non-interpreter path, or `args`
    /// exceed count or length bounds or contain control or format characters
    /// or the Unicode line (U+2028) or paragraph (U+2029) separator.
    pub fn new(
        install_origin: AiHarnessInstallOrigin,
        executable: impl Into<String>,
        args: impl IntoIterator<Item = String>,
    ) -> Result<Self, AiError> {
        if !install_origin.allows_reviewed_auto_update() {
            return Err(AiError::InvalidConfiguration(
                "install origin does not allow reviewed auto-update".to_owned(),
            ));
        }
        let executable = executable.into();
        if executable.is_empty()
            || executable.len() > MAX_AI_HARNESS_COMMAND_BYTES
            || executable.chars().any(is_invalid_command_character)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI harness updater executable".to_owned(),
            ));
        }
        let path = Path::new(&executable);
        if !path.is_absolute()
            || executable
                .split(['/', '\\'])
                .any(|segment| matches!(segment, "." | ".."))
            || !path.components().all(|component| {
                matches!(
                    component,
                    Component::Prefix(_) | Component::RootDir | Component::Normal(_)
                )
            })
        {
            return Err(AiError::InvalidConfiguration(
                "AI harness updater executable must be a clean absolute path".to_owned(),
            ));
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            return Err(AiError::InvalidConfiguration(
                "AI harness updater executable must name a file".to_owned(),
            ));
        };
        let lower_name = file_name.to_ascii_lowercase();
        match install_origin {
            AiHarnessInstallOrigin::Npm => {
                if !matches!(lower_name.as_str(), "npm" | "npm.exe") {
                    return Err(AiError::InvalidConfiguration(
                        "Npm update plan executable must be npm".to_owned(),
                    ));
                }
            }
            AiHarnessInstallOrigin::Mise => {
                if !matches!(lower_name.as_str(), "mise" | "mise.exe") {
                    return Err(AiError::InvalidConfiguration(
                        "Mise update plan executable must be mise".to_owned(),
                    ));
                }
            }
            AiHarnessInstallOrigin::NativeInstaller => {
                if is_forbidden_updater_executable_name(&lower_name) {
                    return Err(AiError::InvalidConfiguration(
                        "AI harness updater must not invoke a shell, launcher, or scripting interpreter"
                            .to_owned(),
                    ));
                }
            }
            _ => {
                return Err(AiError::InvalidConfiguration(
                    "install origin does not allow reviewed auto-update".to_owned(),
                ));
            }
        }
        let args: Vec<String> = args.into_iter().collect();
        if args.len() > MAX_AI_HARNESS_UPDATE_ARGV
            || args.iter().any(|arg| {
                arg.len() > MAX_AI_HARNESS_COMMAND_BYTES
                    || arg.chars().any(is_invalid_command_character)
            })
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI harness updater arguments".to_owned(),
            ));
        }
        Ok(Self {
            install_origin,
            executable,
            args,
        })
    }

    /// Verified install origin this plan targets.
    pub const fn install_origin(&self) -> AiHarnessInstallOrigin {
        self.install_origin
    }

    /// Clean absolute executable path (never a shell).
    pub fn executable(&self) -> &str {
        &self.executable
    }

    /// Reviewed fixed argument vector.
    pub fn args(&self) -> &[String] {
        &self.args
    }
}

/// Redacted update advisory for one harness instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessUpdateAdvisory {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Currently observed harness version, if installed.
    pub current_version: Option<String>,
    /// Latest known upstream version, if probeable.
    pub latest_version: Option<String>,
    /// Whether a newer version appears available.
    pub update_available: bool,
    /// Verified installation origin of the observed binary.
    pub install_origin: AiHarnessInstallOrigin,
    /// Whether admin-triggered reviewed auto-update is supported for this origin.
    pub can_auto_update: bool,
    /// Display-only manual update command for operator reference; never executed.
    ///
    /// Validation rejects control and format characters and the Unicode line
    /// and paragraph separators.
    pub manual_command_display_only: Option<String>,
    /// Advisory check time in Unix seconds.
    pub checked_at: i64,
}

impl AiHarnessUpdateAdvisory {
    /// Validates bounds and enforces that non-updatable origins cannot
    /// advertise `can_auto_update = true`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on malformed identifiers/fields or
    /// [`AiError::InvalidConfiguration`] when `can_auto_update` is `true` for
    /// an install origin that does not permit reviewed auto-updates.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.current_version.as_deref(), "current version")?;
        validate_optional_display_text(self.latest_version.as_deref(), "latest version")?;
        validate_timestamp(self.checked_at, "checked_at")?;
        if let Some(command) = &self.manual_command_display_only
            && (command.trim().is_empty()
                || command.len() > MAX_AI_HARNESS_COMMAND_BYTES
                || command.chars().any(is_invalid_command_character))
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness manual update command".to_owned(),
            ));
        }
        if self.can_auto_update && !self.install_origin.allows_reviewed_auto_update() {
            return Err(AiError::InvalidConfiguration(
                "non-updatable install origin cannot advertise auto-update".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Verified outcome returned after a reviewed harness update completes.
///
/// Requires both an observed post-update version and a 64-character lowercase
/// hex SHA-256 digest of the updated binary so callers cannot report success
/// without post-update verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessUpdateOutcome {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Previously observed version before the update, if any.
    pub previous_version: Option<String>,
    /// Newly verified version observed after the update.
    pub observed_version: String,
    /// Verified 64-character lowercase hex SHA-256 digest of the updated binary.
    pub observed_binary_sha256: String,
    /// Verified install origin that executed the reviewed update.
    pub install_origin: AiHarnessInstallOrigin,
    /// Completion timestamp in Unix seconds.
    pub completed_at: i64,
}

impl AiHarnessUpdateOutcome {
    /// Validates post-update verification evidence and origin eligibility.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when `install_origin` cannot
    /// be auto-updated or `observed_binary_sha256` is not a valid SHA-256 hex
    /// digest, or [`AiError::InvalidInput`] on invalid identifiers/versions.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.previous_version.as_deref(), "previous version")?;
        validate_display_text(&self.observed_version, "observed version")?;
        validate_timestamp(self.completed_at, "completed_at")?;
        if !self.install_origin.allows_reviewed_auto_update() {
            return Err(AiError::InvalidConfiguration(
                "update outcome reported a non-updatable install origin".to_owned(),
            ));
        }
        if !valid_sha256(&self.observed_binary_sha256) {
            return Err(AiError::InvalidConfiguration(
                "update outcome missing valid post-update binary SHA-256 digest".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Returns whether a lowercase executable basename names a shell, generic
/// launcher, privilege-escalation wrapper, or scripting interpreter (including
/// suffixed variants such as `bash.real`, `sh.distrib`, `python3.12`, or
/// `node-20`).
fn is_forbidden_updater_executable_name(lower_name: &str) -> bool {
    if matches!(
        lower_name.rsplit('.').next(),
        Some("bat" | "cmd" | "ps1" | "vbs" | "js" | "mjs" | "cjs" | "py" | "pl" | "rb" | "sh")
    ) {
        return true;
    }
    let primary = lower_name.split(['.', '-']).next().unwrap_or(lower_name);
    let alpha_prefix = primary.trim_end_matches(|ch: char| ch.is_ascii_digit());
    let candidates = [lower_name, primary, alpha_prefix];
    candidates.iter().any(|candidate| {
        FORBIDDEN_SHELL_STEMS.contains(candidate)
            || FORBIDDEN_LAUNCHER_OR_INTERPRETER_STEMS.contains(candidate)
    })
}

/// Host-owned maintenance and update service for AI harness instances.
///
/// Implementations must:
/// 1. Authorize [`super::AiHarnessControlPlaneAction::ReadUpdateAdvisory`] for
///    [`Self::check_update`] and admin-gated
///    [`super::AiHarnessControlPlaneAction::ApplyUpdate`] for
///    [`Self::apply_update`];
/// 2. Serialize `apply_update` under a per-instance single-flight lock (see
///    [`super::AiHarnessInstanceLockRegistry`]);
/// 3. Execute only a fixed reviewed [`AiHarnessUpdateArgvPlan`] without a
///    shell and never accept user-supplied commands or arguments;
/// 4. Re-probe version and binary SHA-256 before returning
///    [`AiHarnessUpdateOutcome`].
#[async_trait]
pub trait AiHarnessMaintenanceService: Send + Sync {
    /// Inspects current/latest version and install origin for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on probe failure.
    async fn check_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateAdvisory, AiError>;

    /// Executes the host's reviewed auto-update plan for one instance under
    /// admin authorization and a single-flight per-instance lock.
    ///
    /// Accepts no user-supplied command, executable, or arguments.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::Conflict`]
    /// when another update or credential mutation is already running on the
    /// instance, [`AiError::InvalidConfiguration`] when the install origin is
    /// manual-only or post-update verification fails, or another [`AiError`]
    /// on failure.
    async fn apply_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateOutcome, AiError>;
}
