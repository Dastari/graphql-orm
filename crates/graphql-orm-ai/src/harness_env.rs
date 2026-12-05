//! Validated host environment-variable allowlist for local AI harness
//! subprocesses.
//!
//! Local harness processes never inherit the ambient host environment by
//! default. Hosts that must pass specific host environment variables (for
//! example `LANG`, `TZ`, `SSL_CERT_FILE`, or `HTTPS_PROXY`) opt in by naming
//! them explicitly in an [`AiHarnessEnvironmentAllowlist`].

use std::collections::{BTreeMap, BTreeSet};

use crate::AiError;

/// Maximum number of host environment-variable names permitted in one
/// [`AiHarnessEnvironmentAllowlist`].
pub const MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES: usize = 64;

/// Maximum UTF-8 byte length permitted for one allowlisted environment-variable
/// name.
pub const MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES: usize = 128;

/// Maximum UTF-8 byte length permitted for one forwarded environment-variable
/// value.
pub const MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES: usize = 32 * 1024;

/// Process-injection, dynamic-linker, and shell/interpreter startup variables
/// that are never accepted in a local harness environment allowlist or command
/// environment map.
const DISALLOWED_EXACT_ENV_NAMES: &[&str] = &[
    "BASH_ENV",
    "BASHOPTS",
    "ENV",
    "IFS",
    "JAVA_TOOL_OPTIONS",
    "NODE_OPTIONS",
    "PERL5OPT",
    "PROMPT_COMMAND",
    "PYTHONSTARTUP",
    "RUBYOPT",
    "SHELLOPTS",
    "_JAVA_OPTIONS",
];

/// Validates one environment-variable name for local harness subprocess use.
///
/// Requires a non-empty ASCII portable identifier (`[A-Za-z_][A-Za-z0-9_]*`)
/// bounded by [`MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES`], and refuses
/// dynamic-linker (`LD_*`, `DYLD_*`) and shell/interpreter injection variables.
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] when `name` is empty, oversized,
/// contains invalid characters, or names a disallowed injection variable.
pub fn validate_harness_environment_variable_name(name: &str) -> Result<(), AiError> {
    if name.is_empty() || name.len() > MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES {
        return Err(AiError::InvalidConfiguration(
            "invalid local-harness environment variable name".to_owned(),
        ));
    }
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return Err(AiError::InvalidConfiguration(
            "invalid local-harness environment variable name".to_owned(),
        ));
    };
    if !matches!(first, b'A'..=b'Z' | b'a'..=b'z' | b'_')
        || !bytes.all(|byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_'))
    {
        return Err(AiError::InvalidConfiguration(
            "invalid local-harness environment variable name".to_owned(),
        ));
    }
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || DISALLOWED_EXACT_ENV_NAMES.contains(&upper.as_str())
    {
        return Err(AiError::InvalidConfiguration(
            "disallowed local-harness environment variable name".to_owned(),
        ));
    }
    Ok(())
}

/// Validates one `(name, value)` environment entry destined for a local harness
/// subprocess.
///
/// Checks `name` with [`validate_harness_environment_variable_name`] and
/// rejects values containing NUL bytes or exceeding
/// [`MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES`].
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] when the name or value is invalid.
/// Neither the name nor the value is echoed into the error message.
pub fn validate_harness_environment_entry(name: &str, value: &str) -> Result<(), AiError> {
    validate_harness_environment_variable_name(name)?;
    if value.contains('\0') || value.len() > MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES {
        return Err(AiError::InvalidConfiguration(
            "invalid local-harness environment variable value".to_owned(),
        ));
    }
    Ok(())
}

/// Validated explicit allowlist of host environment-variable names permitted
/// to cross into a local AI harness subprocess.
///
/// Defaults to empty (deny-all): local harness processes never inherit the
/// ambient host environment by default. Hosts that need extra variables (such
/// as `LANG`, `TZ`, `SSL_CERT_FILE`, or `HTTPS_PROXY`) must name them
/// explicitly through [`Self::new`].
///
/// Constructing this type proves only syntactic and injection-denylist
/// validity of the allowlisted names; it does not prove that a host's process
/// launcher cleared the inherited environment (`Command::env_clear`) or
/// enforced operating-system sandbox isolation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiHarnessEnvironmentAllowlist {
    variables: BTreeSet<String>,
}

impl AiHarnessEnvironmentAllowlist {
    /// Returns an empty deny-all environment allowlist.
    pub const fn empty() -> Self {
        Self {
            variables: BTreeSet::new(),
        }
    }

    /// Builds a validated environment-variable allowlist from explicit names.
    ///
    /// Duplicate valid names are deduplicated deterministically.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any variable name fails
    /// [`validate_harness_environment_variable_name`] or when the deduplicated
    /// set exceeds [`MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES`].
    pub fn new<I, S>(names: I) -> Result<Self, AiError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut variables = BTreeSet::new();
        for name in names {
            let name = name.into();
            validate_harness_environment_variable_name(&name)?;
            variables.insert(name);
            if variables.len() > MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES {
                return Err(AiError::InvalidConfiguration(
                    "local-harness environment allowlist exceeds maximum entries".to_owned(),
                ));
            }
        }
        Ok(Self { variables })
    }

    /// Returns `true` when no host environment variables are allowlisted.
    pub fn is_empty(&self) -> bool {
        self.variables.is_empty()
    }

    /// Returns the number of allowlisted variable names.
    pub fn len(&self) -> usize {
        self.variables.len()
    }

    /// Returns `true` when `name` is explicitly allowlisted.
    pub fn contains(&self, name: &str) -> bool {
        self.variables.contains(name)
    }

    /// Returns the deterministic sorted set of allowlisted variable names.
    pub const fn variables(&self) -> &BTreeSet<String> {
        &self.variables
    }

    /// Iterates over allowlisted variable names in sorted order.
    pub fn iter(&self) -> std::collections::btree_set::Iter<'_, String> {
        self.variables.iter()
    }

    /// Filters an ambient `(name, value)` environment iterator down to only
    /// entries whose exact variable name is present in this allowlist.
    ///
    /// Returns an empty map immediately when the allowlist is empty.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when an allowlisted entry's
    /// value contains a NUL byte or exceeds
    /// [`MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES`].
    pub fn filter_environment<K, V>(
        &self,
        ambient: impl IntoIterator<Item = (K, V)>,
    ) -> Result<BTreeMap<String, String>, AiError>
    where
        K: AsRef<str>,
        V: AsRef<str>,
    {
        if self.variables.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut filtered = BTreeMap::new();
        for (key, value) in ambient {
            let key = key.as_ref();
            if self.variables.contains(key) {
                let value = value.as_ref();
                validate_harness_environment_entry(key, value)?;
                filtered.insert(key.to_owned(), value.to_owned());
            }
        }
        Ok(filtered)
    }

    /// Collects only the allowlisted variables from the current process
    /// environment (`std::env::vars()`), omitting all other host variables.
    ///
    /// Returns an empty map immediately without reading `std::env::vars()`
    /// when the allowlist is empty. Launchers should call
    /// `Command::env_clear()` and pass only the returned map (plus any
    /// launcher-owned isolation variables).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when an allowlisted host
    /// variable's value fails [`validate_harness_environment_entry`].
    pub fn collect_process_environment(&self) -> Result<BTreeMap<String, String>, AiError> {
        if self.variables.is_empty() {
            return Ok(BTreeMap::new());
        }
        self.filter_environment(std::env::vars())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_allowlist_is_default_and_filters_everything() {
        let allowlist = AiHarnessEnvironmentAllowlist::default();
        assert!(allowlist.is_empty());
        assert_eq!(allowlist.len(), 0);
        assert_eq!(allowlist, AiHarnessEnvironmentAllowlist::empty());

        let ambient = [
            ("PATH", "/usr/bin:/bin"),
            ("AWS_SECRET_ACCESS_KEY", "synthetic-secret"),
            ("LANG", "C.UTF-8"),
        ];
        assert!(
            allowlist
                .filter_environment(ambient)
                .expect("empty allowlist filters cleanly")
                .is_empty()
        );
        assert!(
            allowlist
                .collect_process_environment()
                .expect("empty allowlist collects empty map")
                .is_empty()
        );
    }

    #[test]
    fn opt_in_allowlist_forwards_only_named_variables() {
        let allowlist = AiHarnessEnvironmentAllowlist::new(["LANG", "TZ", "LANG"])
            .expect("valid names should build");
        assert_eq!(allowlist.len(), 2);
        assert!(allowlist.contains("LANG"));
        assert!(allowlist.contains("TZ"));
        assert!(!allowlist.contains("AWS_SECRET_ACCESS_KEY"));

        let filtered = allowlist
            .filter_environment([
                ("LANG", "C.UTF-8"),
                ("TZ", "UTC"),
                ("AWS_SECRET_ACCESS_KEY", "synthetic-secret"),
                ("SERVICE_INTERNAL_ENDPOINT", "https://internal.invalid"),
            ])
            .expect("valid values should filter");
        assert_eq!(
            filtered,
            BTreeMap::from([
                ("LANG".to_owned(), "C.UTF-8".to_owned()),
                ("TZ".to_owned(), "UTC".to_owned()),
            ])
        );
    }

    #[test]
    fn allowlist_rejects_malformed_oversized_and_injection_variables() {
        for bad in [
            "",
            "1BAD",
            "FOO=BAR",
            "FOO BAR",
            "FOO-BAR",
            "BAD\nNAME",
            "BAD\0NAME",
            "LD_PRELOAD",
            "ld_preload",
            "LD_LIBRARY_PATH",
            "LD_AUDIT",
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
            "BASH_ENV",
            "ENV",
            "IFS",
            "PROMPT_COMMAND",
            "NODE_OPTIONS",
            "PYTHONSTARTUP",
            "PERL5OPT",
            "RUBYOPT",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
        ] {
            assert!(
                matches!(
                    AiHarnessEnvironmentAllowlist::new([bad]),
                    Err(AiError::InvalidConfiguration(_))
                ),
                "allowlist must reject {bad:?}"
            );
        }

        let too_long_name = "A".repeat(MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES + 1);
        assert!(matches!(
            AiHarnessEnvironmentAllowlist::new([too_long_name]),
            Err(AiError::InvalidConfiguration(_))
        ));

        let too_many: Vec<String> = (0..=MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES)
            .map(|idx| format!("VAR_{idx}"))
            .collect();
        assert!(matches!(
            AiHarnessEnvironmentAllowlist::new(too_many),
            Err(AiError::InvalidConfiguration(_))
        ));

        let allowlist = AiHarnessEnvironmentAllowlist::new(["LANG"]).expect("valid");
        assert!(matches!(
            allowlist.filter_environment([("LANG", "C\0UTF-8")]),
            Err(AiError::InvalidConfiguration(_))
        ));
        let huge = "x".repeat(MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES + 1);
        assert!(matches!(
            allowlist.filter_environment([("LANG", huge.as_str())]),
            Err(AiError::InvalidConfiguration(_))
        ));
    }
}
