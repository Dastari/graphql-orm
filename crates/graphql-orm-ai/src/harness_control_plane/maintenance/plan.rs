//! Validated fixed-argv update plan contract.

use std::path::{Component, Path};

use crate::AiError;
use crate::harness_text::is_invalid_command_character;

use super::super::{MAX_AI_HARNESS_COMMAND_BYTES, MAX_AI_HARNESS_UPDATE_ARGV};
use super::executable_policy::is_forbidden_updater_executable_name;
use super::origin::AiHarnessInstallOrigin;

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
