//! Verified installation origin classification for AI harness binaries.

use async_graphql::Enum;
use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::plan::AiHarnessUpdateArgvPlan;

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
