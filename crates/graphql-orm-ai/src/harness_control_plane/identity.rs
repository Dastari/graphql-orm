use std::fmt;

use async_graphql::Enum;
use serde::{Deserialize, Serialize};

use crate::AiError;

#[cfg(doc)]
use super::limits::{MAX_AI_HARNESS_DRIVER_KIND_BYTES, MAX_AI_HARNESS_IDENTIFIER_BYTES};
use super::validation::{validate_driver_kind, validate_instance_id};

/// Validated lowercase identifier for an AI harness driver family.
///
/// Separates the harness family (for example `codex`, `claude_code`,
/// `antigravity`, `grok_acp`, or a deployment-registered custom driver) from
/// individual configured account/profile instances ([`AiHarnessInstanceId`]).
///
/// This identifier is discovery/configuration metadata only and proves neither
/// installation nor execution authority.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessDriverKind(String);

impl AiHarnessDriverKind {
    /// Canonical driver kind string for Codex CLI harnesses.
    pub const CODEX: &'static str = "codex";
    /// Canonical driver kind string for Claude Code CLI harnesses.
    pub const CLAUDE_CODE: &'static str = "claude_code";
    /// Canonical driver kind string for Antigravity CLI harnesses.
    pub const ANTIGRAVITY: &'static str = "antigravity";
    /// Canonical driver kind string for Grok ACP harnesses.
    pub const GROK_ACP: &'static str = "grok_acp";

    /// Creates a validated driver kind identifier.
    ///
    /// Accepted values are 1..=64 ASCII bytes, start with a lowercase letter or
    /// digit, and contain only lowercase ASCII letters, digits, `_`, or `-`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when `value` is empty, exceeds
    /// [`MAX_AI_HARNESS_DRIVER_KIND_BYTES`], or contains disallowed characters.
    pub fn new(value: impl Into<String>) -> Result<Self, AiError> {
        let value = value.into();
        validate_driver_kind(&value)?;
        Ok(Self(value))
    }

    /// Returns the well-known `codex` driver kind.
    pub fn codex() -> Self {
        Self(Self::CODEX.to_owned())
    }

    /// Returns the well-known `claude_code` driver kind.
    pub fn claude_code() -> Self {
        Self(Self::CLAUDE_CODE.to_owned())
    }

    /// Returns the well-known `antigravity` driver kind.
    pub fn antigravity() -> Self {
        Self(Self::ANTIGRAVITY.to_owned())
    }

    /// Returns the well-known `grok_acp` driver kind.
    pub fn grok_acp() -> Self {
        Self(Self::GROK_ACP.to_owned())
    }

    /// Returns the validated driver kind string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessDriverKind {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessDriverKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessDriverKind {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AiHarnessDriverKind> for String {
    fn from(value: AiHarnessDriverKind) -> Self {
        value.0
    }
}

/// Validated identifier for one isolated harness instance (account/profile).
///
/// Distinct instances of the same [`AiHarnessDriverKind`] carry separate
/// credentials, isolated profile directories, and independent quota windows.
///
/// Accepted values are 1..=128 ASCII bytes, start with an ASCII alphanumeric
/// character, contain only ASCII alphanumeric characters, `_`, `-`, `.`, or
/// `:`, and never contain `..`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AiHarnessInstanceId(String);

impl AiHarnessInstanceId {
    /// Creates a validated harness instance identifier.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when `value` is empty, exceeds
    /// [`MAX_AI_HARNESS_IDENTIFIER_BYTES`], contains `..`, or includes
    /// disallowed characters.
    pub fn new(value: impl Into<String>) -> Result<Self, AiError> {
        let value = value.into();
        validate_instance_id(&value)?;
        Ok(Self(value))
    }

    /// Returns the validated instance identifier string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AiHarnessInstanceId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for AiHarnessInstanceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for AiHarnessInstanceId {
    type Error = AiError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AiHarnessInstanceId> for String {
    fn from(value: AiHarnessInstanceId) -> Self {
        value.0
    }
}

/// Explicit per-instance consent state governing host-side probing of local
/// harness account and usage state.
///
/// Defaults to [`Self::Unset`], which is fail-closed: hosts and drivers must
/// treat only [`Self::Allowed`] as consent to probe local usage/quota state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessUsageAccess {
    /// Consent has not yet been recorded (fail-closed).
    #[default]
    Unset,
    /// Host-side local account/usage/quota probing is explicitly permitted.
    Allowed,
    /// Host-side local account/usage/quota probing is explicitly denied.
    Denied,
}

impl AiHarnessUsageAccess {
    /// Returns whether host-side probing of local usage/quota state is allowed.
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }
}
