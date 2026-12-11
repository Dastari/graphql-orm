//! Validated host environment-variable allowlist for local AI harness
//! subprocesses.
//!
//! Local harness processes never inherit the ambient host environment by
//! default. Hosts that must pass specific host environment variables (for
//! example `LANG`, `TZ`, `SSL_CERT_FILE`, or `HTTPS_PROXY`) opt in by naming
//! them explicitly in an [`AiHarnessEnvironmentAllowlist`].

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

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

/// Case-insensitive prefixes for dynamic-linker, interpreter, and tool-config
/// injection variables that are never accepted in a local harness environment
/// allowlist or command environment map.
const DISALLOWED_ENV_NAME_PREFIXES: &[&str] = &["LD_", "DYLD_", "PYTHON", "PERL5", "GIT_CONFIG"];

/// Process-injection, dynamic-linker, and shell/interpreter startup variables
/// that are never accepted in a local harness environment allowlist or command
/// environment map.
const DISALLOWED_EXACT_ENV_NAMES: &[&str] = &[
    "BASHOPTS",
    "BASH_ENV",
    "ENV",
    "GCONV_PATH",
    "GIT_EXEC_PATH",
    "GIT_SSH_COMMAND",
    "IFS",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "LUA_INIT",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PERLLIB",
    "PROMPT_COMMAND",
    "RUBYLIB",
    "RUBYOPT",
    "SHELLOPTS",
    "SSLKEYLOGFILE",
    "ZDOTDIR",
    "_JAVA_OPTIONS",
];

/// Validates one environment-variable name for local harness subprocess use.
///
/// Requires a non-empty ASCII portable identifier (`[A-Za-z_][A-Za-z0-9_]*`)
/// bounded by [`MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES`], and refuses
/// dynamic-linker (`LD_*`, `DYLD_*`), interpreter (`PYTHON*`, `PERL5*`,
/// `PERLLIB`, `RUBYOPT`, `RUBYLIB`, `NODE_OPTIONS`, `NODE_PATH`,
/// `JAVA_TOOL_OPTIONS`, `JDK_JAVA_OPTIONS`, `_JAVA_OPTIONS`, `LUA_INIT`),
/// Git/shell/loader (`GIT_CONFIG*`, `GIT_SSH_COMMAND`, `GIT_EXEC_PATH`,
/// `GCONV_PATH`, `ZDOTDIR`, `BASH_ENV`, `ENV`, `IFS`, `PROMPT_COMMAND`,
/// `SHELLOPTS`, `BASHOPTS`), and TLS key-logging (`SSLKEYLOGFILE`) variables.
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
    if DISALLOWED_ENV_NAME_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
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
    /// environment (`std::env::vars_os()`), omitting all other host variables.
    ///
    /// Unrelated host variables (including those with non-UTF-8 keys or values)
    /// are ignored without panicking. Returns an empty map immediately without
    /// reading the process environment when the allowlist is empty. Launchers
    /// should call `Command::env_clear()` and pass only the returned map (plus
    /// any launcher-owned isolation variables).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when an allowlisted host
    /// variable's value is not valid UTF-8 or fails
    /// [`validate_harness_environment_entry`].
    pub fn collect_process_environment(&self) -> Result<BTreeMap<String, String>, AiError> {
        if self.variables.is_empty() {
            return Ok(BTreeMap::new());
        }
        self.filter_os_environment(std::env::vars_os())
    }

    fn filter_os_environment(
        &self,
        ambient: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<BTreeMap<String, String>, AiError> {
        if self.variables.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut filtered = BTreeMap::new();
        for (raw_key, raw_value) in ambient {
            let Ok(key) = raw_key.into_string() else {
                // Non-UTF-8 keys can never match a validated ASCII allowlist
                // entry, so skip them without panicking.
                continue;
            };
            if !self.variables.contains(&key) {
                continue;
            }
            let value = raw_value.into_string().map_err(|_| {
                AiError::InvalidConfiguration(
                    "invalid local-harness environment variable value".to_owned(),
                )
            })?;
            validate_harness_environment_entry(&key, &value)?;
            filtered.insert(key, value);
        }
        Ok(filtered)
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
            "NODE_PATH",
            "PYTHONSTARTUP",
            "PYTHONPATH",
            "pythonpath",
            "PYTHONHOME",
            "PYTHONWARNINGS",
            "PYTHONINSPECT",
            "PERL5OPT",
            "PERL5LIB",
            "perl5db",
            "PERLLIB",
            "RUBYOPT",
            "RUBYLIB",
            "JAVA_TOOL_OPTIONS",
            "JDK_JAVA_OPTIONS",
            "_JAVA_OPTIONS",
            "GCONV_PATH",
            "ZDOTDIR",
            "GIT_CONFIG",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_PARAMETERS",
            "git_config_count",
            "GIT_SSH_COMMAND",
            "GIT_EXEC_PATH",
            "LUA_INIT",
            "SSLKEYLOGFILE",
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

    #[cfg(unix)]
    #[test]
    fn os_environment_collection_ignores_unrelated_non_utf8_and_fails_closed_on_allowlisted() {
        use std::os::unix::ffi::OsStringExt;

        let bad_key = OsString::from_vec(vec![b'B', b'A', b'D', 0xFF]);
        let bad_value = OsString::from_vec(vec![b'v', b'a', b'l', 0xFE]);

        let allowlist = AiHarnessEnvironmentAllowlist::new(["LANG"]).expect("valid allowlist");

        // (a) Unrelated non-UTF-8 keys and unrelated non-UTF-8 values are
        // skipped cleanly without panicking.
        let collected = allowlist
            .filter_os_environment([
                (bad_key.clone(), OsString::from("ignored")),
                (OsString::from("UNRELATED_BIN"), bad_value.clone()),
                (OsString::from("LANG"), OsString::from("C.UTF-8")),
            ])
            .expect("unrelated non-UTF-8 host variables must not fail or panic");
        assert_eq!(
            collected,
            BTreeMap::from([("LANG".to_owned(), "C.UTF-8".to_owned())])
        );

        // (b) An allowlisted variable whose value is non-UTF-8 fails closed
        // without echoing the value.
        let err = allowlist
            .filter_os_environment([
                (bad_key, OsString::from("ignored")),
                (OsString::from("LANG"), bad_value),
            ])
            .expect_err("allowlisted non-UTF-8 value must fail closed");
        assert!(matches!(err, AiError::InvalidConfiguration(_)));
    }
}
