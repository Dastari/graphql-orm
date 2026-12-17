//! Closed Claude Code CLI launch profile, canonical argv builder, and
//! forbidden flag/environment denylists.
//!
//! Verified against `claude --help` (`2.1.351 (Claude Code)`):
//! `-p`, `--verbose`, `--input-format stream-json`,
//! `--output-format stream-json`, `--replay-user-messages`,
//! `--include-partial-messages`, `--model`, `--effort`, `--system-prompt`,
//! `--system-prompt-snapshot on`, `--tools ""`, `--restricted`, `--safe-mode`,
//! `--setting-sources ""`, `--settings`, `--strict-mcp-config`,
//! `--mcp-config`, `--allowedTools`, `--permission-mode dontAsk`,
//! `--permission-prompts none`, `--disable-slash-commands`, `--no-chrome`,
//! `--prompt-suggestions false`, and `--no-session-persistence`.
//! `--max-turns` is not present in `claude --help` on 2.1.351, so turn/round
//! limits are enforced in the wire protocol state machine instead.

use sha2::{Digest, Sha256};

use crate::providers::claude_code::{BROKER_SERVER_NAME, broker_tool_name};
use crate::{
    AiHarnessEnvironmentAllowlist, ModelReasoningEffort, ModelToolDefinition, ProviderError,
};

/// Default frozen hardening JSON passed via `--settings`.
pub(super) const DEFAULT_HARDENING_SETTINGS_JSON: &str =
    r#"{"autoCompactEnabled":false,"disableAllHooks":true,"includeCoAuthoredBy":false}"#;

/// Fixed hardening environment variables that factories should apply on top of
/// `Command::env_clear()` alongside the instance's `HOME` /
/// `CLAUDE_CONFIG_DIR`.
const HARDENING_ENVIRONMENT: &[(&str, &str)] = &[
    ("DISABLE_AUTOUPDATER", "1"),
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
];

/// Exact CLI flags forbidden in every Claude Code harness registration.
const FORBIDDEN_EXACT_FLAGS: &[&str] = &[
    "--bare",
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
    "--allow-account-switch",
    "--fallback-model",
    "--add-dir",
    "--agents",
    "--agent",
    "--betas",
    "--file",
    "-d",
    "--debug",
    "--debug-file",
    "-c",
    "--continue",
    "-r",
    "--resume",
    "--session-id",
    "--fork-session",
    "--bg",
    "--background",
    "-w",
    "--worktree",
    "--ide",
    "--chrome",
    "--remote-control",
    "--remote-control-session-name-prefix",
    "--cloud",
    "--teleport",
    "--from-pr",
    "--desktop",
    "--environment",
    "--tmux",
    "--brief",
    "--include-hook-events",
    "--forward-subagent-text",
    "--append-system-prompt",
];

/// CLI flag prefixes forbidden in every Claude Code harness registration.
const FORBIDDEN_FLAG_PREFIXES: &[&str] = &["--plugin-", "--debug"];

/// Environment variables forbidden from crossing into a Claude Code harness
/// process to prevent silent billing-path or endpoint switching (D1(a)).
const FORBIDDEN_EXACT_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_SIMPLE",
];

/// Closed crate-owned launch profile for the run-scoped `BrokerOnly` Claude
/// Code CLI harness (`--no-session-persistence`).
///
/// The profile owns the canonical argument vector hashed into the registration
/// identity, the expected `apiKeySource` attested at init (`"none"` for
/// dedicated-config-dir OAuth sign-in per D1(a)), the frozen `--settings`
/// payload, and the denylist-validated host environment allowlist. The process
/// factory remains responsible for executing the exact returned argv against
/// the attested resolved regular executable image, calling `env_clear()`,
/// pointing `CLAUDE_CONFIG_DIR` at the isolated service-account directory,
/// verifying no managed-policy settings or managed hooks exist, and applying
/// its external OS sandbox.
#[derive(Clone, PartialEq, Eq)]
pub struct AiClaudeCodeLaunchProfile {
    include_partial_messages: bool,
    api_key_source: String,
    settings_json: String,
    environment_allowlist: AiHarnessEnvironmentAllowlist,
    allow_proxy_variables: bool,
    fingerprint: String,
}

impl std::fmt::Debug for AiClaudeCodeLaunchProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClaudeCodeLaunchProfile")
            .field("include_partial_messages", &self.include_partial_messages)
            .field("allow_proxy_variables", &self.allow_proxy_variables)
            .field("allowlist_entries", &self.environment_allowlist.len())
            .finish_non_exhaustive()
    }
}

impl Default for AiClaudeCodeLaunchProfile {
    fn default() -> Self {
        Self::broker_only_v1()
    }
}

impl AiClaudeCodeLaunchProfile {
    /// Creates the default closed `BrokerOnly` run-scoped launch profile
    /// (`--no-session-persistence`, streaming partial deltas off, OAuth
    /// `apiKeySource == "none"`, empty environment allowlist).
    #[must_use]
    pub fn broker_only_v1() -> Self {
        let mut profile = Self {
            include_partial_messages: false,
            api_key_source: "none".to_owned(),
            settings_json: DEFAULT_HARDENING_SETTINGS_JSON.to_owned(),
            environment_allowlist: AiHarnessEnvironmentAllowlist::empty(),
            allow_proxy_variables: false,
            fingerprint: String::new(),
        };
        profile.refresh_fingerprint();
        profile
    }

    /// Enables or disables `--include-partial-messages` for incremental
    /// `stream_event` text-delta delivery.
    #[must_use]
    pub fn with_include_partial_messages(mut self, enabled: bool) -> Self {
        self.include_partial_messages = enabled;
        self.refresh_fingerprint();
        self
    }

    /// Sets the expected `system/init` `apiKeySource` attestation value.
    /// Defaults to `"none"` (dedicated `CLAUDE_CONFIG_DIR` OAuth sign-in).
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for empty, oversized,
    /// or control-bearing values.
    pub fn with_api_key_source(mut self, source: impl Into<String>) -> Result<Self, ProviderError> {
        let source = source.into();
        if source.is_empty()
            || source.len() > 64
            || source.chars().any(char::is_control)
            || source.trim() != source
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Claude Code apiKeySource".to_owned(),
            ));
        }
        self.api_key_source = source;
        self.refresh_fingerprint();
        Ok(self)
    }

    /// Sets a validated host environment allowlist, refusing every forbidden
    /// Claude billing/endpoint variable and all `*_PROXY` variables.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when any allowlisted
    /// variable appears on the Claude Code environment denylist.
    pub fn with_environment_allowlist(
        self,
        allowlist: AiHarnessEnvironmentAllowlist,
    ) -> Result<Self, ProviderError> {
        self.with_environment_allowlist_and_proxy_policy(allowlist, false)
    }

    /// Sets a validated host environment allowlist, optionally permitting
    /// `*_PROXY` variables when explicitly named by deployment egress policy.
    ///
    /// Billing-path and endpoint overrides (`ANTHROPIC_API_KEY`,
    /// `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
    /// `CLAUDE_CODE_USE_{BEDROCK,VERTEX,FOUNDRY}`, `CLAUDE_CODE_OAUTH_TOKEN`,
    /// `CLAUDE_CODE_SIMPLE`) are always refused.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when any allowlisted
    /// variable appears on the denylist.
    pub fn with_environment_allowlist_and_proxy_policy(
        mut self,
        allowlist: AiHarnessEnvironmentAllowlist,
        allow_proxy_variables: bool,
    ) -> Result<Self, ProviderError> {
        Self::validate_environment_allowlist(&allowlist, allow_proxy_variables)?;
        self.environment_allowlist = allowlist;
        self.allow_proxy_variables = allow_proxy_variables;
        self.refresh_fingerprint();
        Ok(self)
    }

    /// Validates an environment allowlist against the Claude Code denylist.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] if any variable is
    /// forbidden. Neither variable names nor values are echoed into errors.
    pub fn validate_environment_allowlist(
        allowlist: &AiHarnessEnvironmentAllowlist,
        allow_proxy_variables: bool,
    ) -> Result<(), ProviderError> {
        for name in allowlist.iter() {
            Self::validate_environment_variable(name, allow_proxy_variables)?;
        }
        Ok(())
    }

    /// Validates one environment variable name against the Claude Code
    /// denylist.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the variable is
    /// forbidden.
    pub fn validate_environment_variable(
        name: &str,
        allow_proxy_variables: bool,
    ) -> Result<(), ProviderError> {
        let upper = name.to_ascii_uppercase();
        if FORBIDDEN_EXACT_ENV_VARS.contains(&upper.as_str())
            || (!allow_proxy_variables && upper.ends_with("_PROXY"))
        {
            return Err(ProviderError::InvalidConfiguration(
                "disallowed Claude Code environment variable".to_owned(),
            ));
        }
        Ok(())
    }

    /// Validates a CLI argument list against the Claude Code forbidden-flag
    /// denylist (including `--bare`, retained-session flags `--resume`/`-r`/
    /// `--session-id`/`--continue`/`-c`/`--fork-session` in split, `=value`,
    /// attached short-value like `-r<id>`, and grouped short-flag like `-pc` /
    /// `-cp` forms, permission bypasses, plugins, hooks, fallback models,
    /// worktrees, IDE/Chrome, and remote/cloud flags).
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] if any forbidden flag
    /// appears in `arguments`.
    pub fn validate_cli_arguments<S: AsRef<str>>(arguments: &[S]) -> Result<(), ProviderError> {
        for raw in arguments {
            let arg = raw.as_ref();
            if arg.contains('\0') {
                return Err(ProviderError::InvalidConfiguration(
                    "invalid Claude Code CLI argument".to_owned(),
                ));
            }
            let flag = arg.split_once('=').map_or(arg, |(name, _)| name);
            let is_attached_or_grouped_short = flag
                .strip_prefix('-')
                .is_some_and(|rest| !rest.starts_with('-') && rest.len() > 1);
            if FORBIDDEN_EXACT_FLAGS.contains(&flag)
                || FORBIDDEN_FLAG_PREFIXES
                    .iter()
                    .any(|prefix| flag.starts_with(prefix))
                || is_attached_or_grouped_short
            {
                return Err(ProviderError::InvalidConfiguration(
                    "disallowed Claude Code CLI flag".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Fixed hardening environment pairs recommended after `Command::env_clear()`.
    #[must_use]
    pub const fn hardening_environment() -> &'static [(&'static str, &'static str)] {
        HARDENING_ENVIRONMENT
    }

    /// Whether partial streaming message deltas (`--include-partial-messages`)
    /// are enabled.
    #[must_use]
    pub const fn include_partial_messages(&self) -> bool {
        self.include_partial_messages
    }

    /// Expected `apiKeySource` attested in `system/init`.
    #[must_use]
    pub fn api_key_source(&self) -> &str {
        &self.api_key_source
    }

    /// Frozen hardening JSON passed via `--settings`.
    #[must_use]
    pub fn settings_json(&self) -> &str {
        &self.settings_json
    }

    /// Validated host environment allowlist.
    #[must_use]
    pub const fn environment_allowlist(&self) -> &AiHarnessEnvironmentAllowlist {
        &self.environment_allowlist
    }

    /// Stable content fingerprint included in the registration identity.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Produces the exact canonical CLI argument vector (excluding `argv[0]`)
    /// for one frozen run-scoped Claude Code registration.
    ///
    /// Every flag in this vector was verified against `claude --help`
    /// (`2.1.351 (Claude Code)`).
    pub(super) fn build_arguments(
        &self,
        model: &str,
        effort: ModelReasoningEffort,
        bootstrap: &str,
        tools: &[ModelToolDefinition],
    ) -> Result<Vec<String>, ProviderError> {
        let mut args = vec![
            "-p".to_owned(),
            "--verbose".to_owned(),
            "--input-format".to_owned(),
            "stream-json".to_owned(),
            "--output-format".to_owned(),
            "stream-json".to_owned(),
            "--replay-user-messages".to_owned(),
        ];
        if self.include_partial_messages {
            args.push("--include-partial-messages".to_owned());
        }
        args.extend([
            "--model".to_owned(),
            model.to_owned(),
            "--effort".to_owned(),
            effort.as_str().to_owned(),
            "--system-prompt".to_owned(),
            bootstrap.to_owned(),
            "--system-prompt-snapshot".to_owned(),
            "on".to_owned(),
            "--tools".to_owned(),
            String::new(),
            "--restricted".to_owned(),
            "--safe-mode".to_owned(),
            "--setting-sources".to_owned(),
            String::new(),
            "--settings".to_owned(),
            self.settings_json.clone(),
            "--strict-mcp-config".to_owned(),
        ]);

        let mcp_config = if tools.is_empty() {
            r#"{"mcpServers":{}}"#.to_owned()
        } else {
            serde_json::to_string(&serde_json::json!({
                "mcpServers": {
                    BROKER_SERVER_NAME: {
                        "type": "sdk",
                        "name": BROKER_SERVER_NAME,
                    }
                }
            }))
            .map_err(|_| ProviderError::InvalidRequest)?
        };
        args.extend(["--mcp-config".to_owned(), mcp_config]);

        if !tools.is_empty() {
            let mut allowed: Vec<String> = tools
                .iter()
                .map(|tool| broker_tool_name(&tool.provider_name))
                .collect();
            allowed.sort();
            args.extend(["--allowedTools".to_owned(), allowed.join(",")]);
        }

        args.extend([
            "--permission-mode".to_owned(),
            "dontAsk".to_owned(),
            "--permission-prompts".to_owned(),
            "none".to_owned(),
            "--disable-slash-commands".to_owned(),
            "--no-chrome".to_owned(),
            "--prompt-suggestions".to_owned(),
            "false".to_owned(),
            "--no-session-persistence".to_owned(),
        ]);

        Self::validate_cli_arguments(&args)?;
        Ok(args)
    }

    fn refresh_fingerprint(&mut self) {
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/claude-code-launch-profile/v1\0");
        hasher.update([u8::from(self.include_partial_messages)]);
        hasher.update([u8::from(self.allow_proxy_variables)]);
        for value in [&self.api_key_source, &self.settings_json] {
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        }
        hasher.update((self.environment_allowlist.len() as u64).to_be_bytes());
        for var in self.environment_allowlist.iter() {
            hasher.update((var.len() as u64).to_be_bytes());
            hasher.update(var.as_bytes());
        }
        self.fingerprint = hex::encode(hasher.finalize());
    }
}
