//! Credential-free executable compatibility evidence for the Claude Code CLI,
//! separate from model probes.

use std::collections::BTreeSet;

use crate::{AiProviderLaunchRefusal, ProviderError};

/// Nonempty exact release allow-list for the `claude` executable, bounded to
/// 64 input entries. No ranges, wildcards, prereleases, build metadata, or
/// leading zeroes are accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiClaudeCodeSupportedVersions(BTreeSet<String>);

impl AiClaudeCodeSupportedVersions {
    /// Validates and canonicalizes an exact `major.minor.patch` allow-list.
    ///
    /// # Errors
    ///
    /// Returns a content-free [`ProviderError::InvalidConfiguration`] for
    /// empty, malformed, or oversized input.
    pub fn exact<I, S>(versions: I) -> Result<Self, ProviderError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut result = BTreeSet::new();
        for (index, version) in versions.into_iter().enumerate() {
            let version = version.as_ref();
            if index >= 64 || !is_exact_release(version) {
                return Err(invalid());
            }
            result.insert(version.to_owned());
        }
        if result.is_empty() {
            return Err(invalid());
        }
        Ok(Self(result))
    }

    /// Iterates over the canonicalized exact versions in sorted order.
    pub fn versions(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Whether `version` is present in the exact allow-list.
    pub fn contains(&self, version: &str) -> bool {
        self.0.contains(version)
    }
}

fn invalid() -> ProviderError {
    ProviderError::InvalidConfiguration("invalid Claude Code supported versions".to_owned())
}

pub(super) fn is_exact_release(version: &str) -> bool {
    if version.len() > 32 {
        return false;
    }
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u32>().is_ok()
        })
}

/// Closed content-free compatibility result for the `claude` CLI binary.
/// This grants no protocol, credential, or tool authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiClaudeCodeVersionReadiness {
    /// No version allow-list declared; factory admission governs readiness.
    NotDeclared,
    /// Observed image and version match the registration and exact allow-list.
    Supported,
    /// Observed release is outside the exact allow-list.
    Unsupported,
    /// Factory has not supplied fresh executable evidence.
    Missing,
    /// Output was not the bounded strict Claude Code CLI version format.
    Unparseable,
    /// Probe failed, exceeded its deadline, or exited unsuccessfully.
    ProbeFailed,
    /// Observed digest or version differs from the reviewed registration.
    IdentityMismatch,
}

impl AiClaudeCodeVersionReadiness {
    /// Whether compatibility policy permits admission.
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::NotDeclared | Self::Supported)
    }

    /// Neutral launch refusal reason, or `None` when the status admits launch.
    pub const fn launch_refusal(self) -> Option<AiProviderLaunchRefusal> {
        match self {
            Self::NotDeclared | Self::Supported => None,
            Self::Unsupported => Some(AiProviderLaunchRefusal::VersionUnsupported),
            Self::Missing => Some(AiProviderLaunchRefusal::EvidenceMissing),
            Self::Unparseable => Some(AiProviderLaunchRefusal::VersionUnreadable),
            Self::ProbeFailed => Some(AiProviderLaunchRefusal::ProbeFailed),
            Self::IdentityMismatch => Some(AiProviderLaunchRefusal::IdentityMismatch),
        }
    }

    /// Stable content-free code safe for metrics, logs, and client errors.
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::NotDeclared => "claude_code_version_not_declared",
            Self::Supported => "claude_code_version_supported",
            Self::Unsupported => "claude_code_version_unsupported",
            Self::Missing => "claude_code_version_missing",
            Self::Unparseable => "claude_code_version_unparseable",
            Self::ProbeFailed => "claude_code_version_probe_failed",
            Self::IdentityMismatch => "claude_code_version_identity_mismatch",
        }
    }
}

/// Trusted factory attestation of `claude --version` from its verified
/// resolved regular executable image.
///
/// Construct only after directly running the fixed resolved absolute
/// executable with cleared environment, disposable empty `HOME` /
/// `CLAUDE_CONFIG_DIR` and working directory, no credentials, bounded stdout
/// (at most 128 bytes), discarded stderr, a bounded deadline, and complete
/// process-tree cleanup. The factory must prevent image replacement between
/// verification, probing, and execution. Debug deliberately excludes even
/// validated executable identity and version.
#[derive(Clone)]
pub struct AiClaudeCodeVersionObservation {
    status: AiClaudeCodeVersionReadiness,
    version: Option<String>,
    digest: Option<String>,
}

impl std::fmt::Debug for AiClaudeCodeVersionObservation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClaudeCodeVersionObservation")
            .field("status", &self.status)
            .finish()
    }
}

impl AiClaudeCodeVersionObservation {
    /// Unavailable observation, including compatibility defaults for factories
    /// that have not supplied fresh executable evidence.
    pub const fn missing() -> Self {
        Self {
            status: AiClaudeCodeVersionReadiness::Missing,
            version: None,
            digest: None,
        }
    }

    /// Failed or timed-out probe; never include raw output in an error.
    pub const fn probe_failed() -> Self {
        Self {
            status: AiClaudeCodeVersionReadiness::ProbeFailed,
            version: None,
            digest: None,
        }
    }

    /// Parses only successful bounded UTF-8 `major.minor.patch (Claude Code)`
    /// output, with one optional LF or CRLF (matching `claude --version`, e.g.
    /// `2.1.351 (Claude Code)`). Invalid evidence is retained only as a closed
    /// code. The digest must come from the factory's verified resolved regular
    /// image, never copied from configuration.
    pub fn from_version_output(stdout: &[u8], success: bool, executable_sha256: &str) -> Self {
        if !success {
            return Self::probe_failed();
        }
        let parsed = (stdout.len() <= 128)
            .then(|| std::str::from_utf8(stdout).ok())
            .flatten()
            .and_then(|s| {
                s.strip_suffix("\r\n")
                    .or_else(|| s.strip_suffix('\n'))
                    .or(Some(s))
            })
            .and_then(|s| s.strip_suffix(" (Claude Code)"))
            .filter(|s| is_exact_release(s));
        let Some(version) = parsed else {
            return Self {
                status: AiClaudeCodeVersionReadiness::Unparseable,
                ..Self::missing()
            };
        };
        if !crate::valid_sha256(executable_sha256) {
            return Self {
                status: AiClaudeCodeVersionReadiness::IdentityMismatch,
                ..Self::missing()
            };
        }
        Self {
            status: AiClaudeCodeVersionReadiness::Supported,
            version: Some(version.to_owned()),
            digest: Some(executable_sha256.to_owned()),
        }
    }

    /// Evaluates this observation against an optional exact allow-list and the
    /// registration's frozen executable SHA-256 digest and version.
    pub(super) fn check(
        &self,
        policy: Option<&AiClaudeCodeSupportedVersions>,
        digest: &str,
        version: &str,
    ) -> AiClaudeCodeVersionReadiness {
        use AiClaudeCodeVersionReadiness as R;
        let Some(policy) = policy else {
            return R::NotDeclared;
        };
        if self.status != R::Supported {
            return self.status;
        }
        let observed = self.version.as_deref().unwrap_or_default();
        if !policy.contains(observed) {
            return R::Unsupported;
        }
        if self.digest.as_deref() != Some(digest) || observed != version {
            return R::IdentityMismatch;
        }
        R::Supported
    }
}
