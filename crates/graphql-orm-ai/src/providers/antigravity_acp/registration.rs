//! Immutable Antigravity ACP registration, reviewed official binary manifest,
//! canonical 3-tool Fixed Broker validation, and request binding.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::launch::AiAntigravityAcpPlatform;
use crate::{
    AI_CAPABILITY_DESCRIBE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID,
    AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE, AiHarnessInstanceId, ModelContinuationMode,
    ModelInputBlock, ModelReasoningEffort, ModelReasoningSummaryRequest, ModelRequest,
    ModelToolDefinition, ProviderError, capability_broker_definitions,
};

/// Canonical deployment profile ID for the Antigravity ACP provider
/// (`ProviderAdapterId::for_profile(ProviderKind::LocalHarness, "acp:antigravity")`).
pub const AI_ANTIGRAVITY_ACP_PROFILE_ID: &str = "acp:antigravity";

/// Canonical official executable basename enforced under the literal
/// `antigravity-acp`-only rule.
pub(crate) const OFFICIAL_EXECUTABLE_BASENAME: &str = "antigravity-acp";

/// Maximum broker tool callbacks permitted in a single interactive run.
pub(crate) const MAX_ANTIGRAVITY_BROKER_CALLS: usize = 256;

/// Maximum model rounds permitted in a single interactive run.
pub(crate) const MAX_ANTIGRAVITY_MODEL_CALLS: u32 = 64;

/// Reviewed official release allowlist.
///
/// Intentionally **empty** in Slice A until an official `antigravity-acp`
/// distribution proves exact binary digest, fixed argv, `BrokerOnly` native
/// isolation, personal OAuth semantics, and authoritative in-band usage
/// accounting. Production launch fails closed with
/// [`crate::AiProviderLaunchRefusal::VersionUnsupported`] while empty.
pub(crate) const REVIEWED_OFFICIAL_RELEASES: &[AiAntigravityAcpReleaseManifestEntry] = &[];

/// Forbidden CLI flags that may never appear in any Antigravity ACP argv.
const FORBIDDEN_CLI_FLAGS: &[&str] = &[
    "-p",
    "--print",
    "--prompt",
    "--headless",
    "--shell",
    "--exec",
    "--endpoint",
    "--base-url",
    "--api-key",
    "--auth-token",
    "--oauth-token",
    "--proxy",
    "--http-proxy",
    "--https-proxy",
    "--resume",
    "-r",
    "--continue",
    "-c",
    "--session-id",
    "--fork-session",
    "--yolo",
    "--allow-all",
    "--dangerously-skip-permissions",
    "--auto-approve",
    "--mcp-config",
    "--add-dir",
    "--worktree",
    "--sandbox",
    "--self-update",
    "--update",
    "--background",
    "--bg",
];

/// Forbidden CLI flag prefixes that may never appear in any Antigravity ACP argv.
const FORBIDDEN_CLI_FLAG_PREFIXES: &[&str] = &[
    "--plugin",
    "--hook",
    "--skill",
    "--dangerously-",
    "--debug",
    "--remote-",
];

/// Execution mode for the Antigravity ACP provider.
///
/// Only [`Self::BrokerOnly`] is supported; workspace/shell/sandbox modes are
/// intentionally absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AiAntigravityAcpExecutionMode {
    /// Native filesystem, terminal, network, ambient MCP, hooks, plugins,
    /// skills, subagents, and background work are disabled; only the three
    /// canonical Fixed Broker tools are reachable.
    BrokerOnly,
}

impl AiAntigravityAcpExecutionMode {
    /// Stable wire and fingerprint identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BrokerOnly => "broker_only",
        }
    }
}

/// Reviewed immutable official release manifest entry for `antigravity-acp`.
///
/// Entries represent audited official binary provenance, target platform,
/// exact SHA-256 digest, exact `--version` stdout string, fixed argument
/// vector, and pinned ACP protocol version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiAntigravityAcpReleaseManifestEntry {
    /// Official distribution provenance label (for example ACP Registry release tag).
    pub provenance: &'static str,
    /// Reviewed host operating system and CPU architecture.
    pub platform: AiAntigravityAcpPlatform,
    /// Reviewed official executable filename (must be `"antigravity-acp"`).
    pub executable_name: &'static str,
    /// Reviewed official release semver (`major.minor.patch`).
    pub version: &'static str,
    /// Exact 64-character lowercase hex SHA-256 digest of the official binary.
    pub executable_sha256: &'static str,
    /// Exact bounded `--version` stdout line (excluding optional trailing LF/CRLF).
    pub exact_version_output: &'static str,
    /// Fixed immutable argument vector passed to the binary (excluding `argv[0]`).
    pub fixed_argv: &'static [&'static str],
    /// Exact pinned ACP protocol version for this release (no optimistic downgrade).
    pub acp_protocol_version: u64,
}

/// Immutable deployment registration for the interactive-only Antigravity ACP
/// provider (`local_harness:acp:antigravity`).
///
/// Constructing this registration validates static configuration invariants and
/// computes a tamper-evident SHA-256 registration fingerprint. It does **not**
/// grant execution, egress, budget, interactive human authorization, or
/// official-release admission proof.
#[derive(Clone)]
pub struct AiAntigravityAcpRegistration {
    platform: AiAntigravityAcpPlatform,
    executable_path: PathBuf,
    executable_sha256: String,
    executable_version: String,
    exact_version_output: String,
    fixed_argv: Vec<String>,
    execution_mode: AiAntigravityAcpExecutionMode,
    isolated_os_user: String,
    empty_cwd: PathBuf,
    model: String,
    bootstrap: String,
    tools: Vec<ModelToolDefinition>,
    maximum_input_bytes: u64,
    maximum_output_tokens: u64,
    maximum_model_calls: u32,
    maximum_broker_calls: usize,
    resolved_entity_reference_delivery: Option<Duration>,
    provider_instance_id: Option<AiHarnessInstanceId>,
    os_lock_dir: PathBuf,
    os_lock_path: PathBuf,
    fingerprint: String,
}

impl std::fmt::Debug for AiAntigravityAcpRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityAcpRegistration")
            .field("profile_id", &AI_ANTIGRAVITY_ACP_PROFILE_ID)
            .field("platform", &self.platform)
            .field("execution_mode", &self.execution_mode)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl AiAntigravityAcpRegistration {
    /// Returns the exact three canonical Fixed Broker tool definitions
    /// (`discover`, `describe`, and `execute`) permitted for Antigravity ACP.
    #[must_use]
    pub fn canonical_fixed_broker_definitions() -> Vec<ModelToolDefinition> {
        let mut selected: Vec<ModelToolDefinition> = capability_broker_definitions()
            .into_iter()
            .filter(|def| {
                matches!(
                    def.tool_id.as_str(),
                    AI_CAPABILITY_DISCOVER_TOOL_ID
                        | AI_CAPABILITY_DESCRIBE_TOOL_ID
                        | AI_CAPABILITY_EXECUTE_TOOL_ID
                )
            })
            .collect();
        selected.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        selected
    }

    /// Creates a validated immutable Antigravity ACP registration bound to
    /// `local_harness:acp:antigravity` and [`AiAntigravityAcpExecutionMode::BrokerOnly`].
    ///
    /// `os_lock_dir` must be a clean absolute directory owned by root or the
    /// host user and must not be a world-writable root (for example `/tmp` or
    /// `/var/tmp`). The cross-process exclusive OS-user lock file path is
    /// derived deterministically from `os_lock_dir` and `isolated_os_user`.
    /// Cross-process exclusion requires all host processes for an isolated OS
    /// user to share the same canonical `os_lock_dir` and inode namespace.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] or
    /// [`ProviderError::InvalidRequest`] when any path, digest, version, argv,
    /// OS user namespace, lock root, model, bootstrap, tool surface, or
    /// resource bound is invalid or violates Antigravity isolation rules.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        platform: AiAntigravityAcpPlatform,
        executable_path: PathBuf,
        executable_sha256: String,
        executable_version: String,
        exact_version_output: String,
        fixed_argv: Vec<String>,
        isolated_os_user: String,
        os_lock_dir: PathBuf,
        empty_cwd: PathBuf,
        model: String,
        bootstrap: String,
        tools: Vec<ModelToolDefinition>,
        maximum_input_bytes: u64,
        maximum_output_tokens: u64,
        maximum_model_calls: u32,
        maximum_broker_calls: usize,
    ) -> Result<Self, ProviderError> {
        validate_clean_absolute_path(&executable_path, "executable_path")?;
        if executable_path.file_name().and_then(|name| name.to_str())
            != Some(OFFICIAL_EXECUTABLE_BASENAME)
        {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp executable basename must be `antigravity-acp`".to_owned(),
            ));
        }
        if is_mutable_or_temp_path(&executable_path) {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp executable cannot reside in a mutable temp or self-update path"
                    .to_owned(),
            ));
        }
        if !crate::valid_sha256(&executable_sha256) {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp executable_sha256 must be a 64-character lowercase hex SHA-256"
                    .to_owned(),
            ));
        }
        if !is_strict_semver(&executable_version) {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp executable_version must be strict major.minor.patch".to_owned(),
            ));
        }
        if exact_version_output.is_empty()
            || exact_version_output.len() > 128
            || exact_version_output.chars().any(char::is_control)
            || exact_version_output
                != format!("{OFFICIAL_EXECUTABLE_BASENAME} {executable_version}")
        {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp exact_version_output must match `antigravity-acp <version>`"
                    .to_owned(),
            ));
        }
        validate_fixed_argv(&fixed_argv)?;
        validate_isolated_os_user(&isolated_os_user)?;
        validate_clean_absolute_path(&os_lock_dir, "os_lock_dir")?;
        if is_direct_world_writable_temp_root(&os_lock_dir) {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp os_lock_dir cannot be a world-writable temp root".to_owned(),
            ));
        }
        let os_lock_path = derive_user_lock_path(&os_lock_dir, &isolated_os_user);
        validate_clean_absolute_path(&os_lock_path, "os_lock_path")?;
        validate_clean_absolute_path(&empty_cwd, "empty_cwd")?;
        if model.is_empty()
            || model.len() > 200
            || model.trim() != model
            || model.chars().any(char::is_control)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid antigravity-acp model identifier".to_owned(),
            ));
        }
        if bootstrap.is_empty() || bootstrap.len() > 64 * 1024 {
            return Err(ProviderError::InvalidConfiguration(
                "invalid antigravity-acp bootstrap instructions".to_owned(),
            ));
        }
        if !(1..=16 * 1024 * 1024).contains(&maximum_input_bytes)
            || !(1..=1_000_000).contains(&maximum_output_tokens)
            || !(1..=MAX_ANTIGRAVITY_MODEL_CALLS).contains(&maximum_model_calls)
            || !(1..=MAX_ANTIGRAVITY_BROKER_CALLS).contains(&maximum_broker_calls)
        {
            return Err(ProviderError::InvalidRequest);
        }

        let canonical_tools = Self::canonical_fixed_broker_definitions();
        let mut sorted_tools = tools;
        sorted_tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        if sorted_tools != canonical_tools {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp requires exactly the three canonical Fixed Broker definitions"
                    .to_owned(),
            ));
        }

        let mut registration = Self {
            platform,
            executable_path,
            executable_sha256,
            executable_version,
            exact_version_output,
            fixed_argv,
            execution_mode: AiAntigravityAcpExecutionMode::BrokerOnly,
            isolated_os_user,
            empty_cwd,
            model,
            bootstrap,
            tools: canonical_tools,
            maximum_input_bytes,
            maximum_output_tokens,
            maximum_model_calls,
            maximum_broker_calls,
            resolved_entity_reference_delivery: None,
            provider_instance_id: None,
            os_lock_dir,
            os_lock_path,
            fingerprint: String::new(),
        };
        registration.refresh_fingerprint();
        Ok(registration)
    }

    /// Opts in to bounded resolved entity-reference delivery over the fenced
    /// ACP write path.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] if `maximum_age` is zero or
    /// exceeds [`AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        if maximum_age.is_zero() || maximum_age > AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
            return Err(ProviderError::InvalidRequest);
        }
        self.resolved_entity_reference_delivery = Some(maximum_age);
        self.refresh_fingerprint();
        Ok(self)
    }

    /// Associates a validated single-instance [`AiHarnessInstanceId`] for
    /// truthful usage-rollup attribution.
    #[must_use]
    pub fn with_provider_instance_id(mut self, instance_id: AiHarnessInstanceId) -> Self {
        self.provider_instance_id = Some(instance_id);
        self.refresh_fingerprint();
        self
    }

    /// Profile ID bound to `ProviderKind::LocalHarness` (`"acp:antigravity"`).
    #[must_use]
    pub const fn provider_profile_id(&self) -> &'static str {
        AI_ANTIGRAVITY_ACP_PROFILE_ID
    }

    /// Target platform for this registration.
    #[must_use]
    pub const fn platform(&self) -> AiAntigravityAcpPlatform {
        self.platform
    }

    /// Absolute path to the official `antigravity-acp` binary.
    #[must_use]
    pub fn executable_path(&self) -> &Path {
        &self.executable_path
    }

    /// Expected 64-character lowercase hex SHA-256 of the official binary.
    #[must_use]
    pub fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    /// Expected strict semver release string.
    #[must_use]
    pub fn executable_version(&self) -> &str {
        &self.executable_version
    }

    /// Expected exact `--version` stdout string.
    #[must_use]
    pub fn exact_version_output(&self) -> &str {
        &self.exact_version_output
    }

    /// Immutable fixed argument vector (excluding `argv[0]`).
    #[must_use]
    pub fn fixed_argv(&self) -> &[String] {
        &self.fixed_argv
    }

    /// Execution mode (always [`AiAntigravityAcpExecutionMode::BrokerOnly`]).
    #[must_use]
    pub const fn execution_mode(&self) -> AiAntigravityAcpExecutionMode {
        self.execution_mode
    }

    /// Dedicated OS user namespace identifier for exclusive single-instance
    /// leasing.
    #[must_use]
    pub fn isolated_os_user(&self) -> &str {
        &self.isolated_os_user
    }

    /// Empty private working directory path used for `session/new`.
    #[must_use]
    pub fn empty_cwd(&self) -> &Path {
        &self.empty_cwd
    }

    /// Frozen model identifier.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Frozen bootstrap instructions.
    #[must_use]
    pub fn bootstrap(&self) -> &str {
        &self.bootstrap
    }

    /// Exact three canonical Fixed Broker tool definitions.
    #[must_use]
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    /// Maximum total input bytes per prompt.
    #[must_use]
    pub const fn maximum_input_bytes(&self) -> u64 {
        self.maximum_input_bytes
    }

    /// Maximum output tokens reserved per prompt.
    #[must_use]
    pub const fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }

    /// Maximum model rounds per prompt.
    #[must_use]
    pub const fn maximum_model_calls(&self) -> u32 {
        self.maximum_model_calls
    }

    /// Maximum Fixed Broker tool callbacks per prompt.
    #[must_use]
    pub const fn maximum_broker_calls(&self) -> usize {
        self.maximum_broker_calls
    }

    /// Optional freshness bound for resolved entity-reference delivery.
    #[must_use]
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    /// Optional single-instance harness ID for usage rollup attribution.
    #[must_use]
    pub fn provider_instance_id(&self) -> Option<&AiHarnessInstanceId> {
        self.provider_instance_id.as_ref()
    }

    /// Trusted host directory under which the deterministic per-OS-user lock
    /// file is stored.
    #[must_use]
    pub fn os_lock_dir(&self) -> &Path {
        &self.os_lock_dir
    }

    /// Mandatory deterministic cross-process lock-file path derived from
    /// [`Self::os_lock_dir`] and [`Self::isolated_os_user`].
    #[must_use]
    pub fn os_lock_path(&self) -> &Path {
        &self.os_lock_path
    }

    /// Tamper-evident 64-character lowercase hex SHA-256 registration fingerprint.
    #[must_use]
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Looks up a matching reviewed official release entry in `allowlist`.
    pub(crate) fn match_reviewed_release<'a>(
        &self,
        allowlist: &'a [AiAntigravityAcpReleaseManifestEntry],
    ) -> Option<&'a AiAntigravityAcpReleaseManifestEntry> {
        allowlist.iter().find(|entry| {
            entry.platform == self.platform
                && entry.executable_name == OFFICIAL_EXECUTABLE_BASENAME
                && entry.version == self.executable_version
                && entry.executable_sha256 == self.executable_sha256
                && entry.exact_version_output == self.exact_version_output
                && entry.fixed_argv.len() == self.fixed_argv.len()
                && entry
                    .fixed_argv
                    .iter()
                    .zip(self.fixed_argv.iter())
                    .all(|(expected, actual)| *expected == actual.as_str())
        })
    }

    /// Validates an inbound [`ModelRequest`] against this frozen registration.
    ///
    /// Enforces a closed request contract: runs [`ModelRequest::validate`],
    /// pins the model, rejects untrusted `instructions`, `output_schema`,
    /// stateless replay or retained continuation payloads, built-in tools,
    /// reasoning effort/summary overrides, missing/zero/excessive
    /// `maximum_output_tokens`, widened/modified tool surfaces, unsupported
    /// input blocks, and `conservative_egress_bytes()` input ceiling overruns.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] or [`ProviderError::Unsupported`]
    /// on any mismatch.
    pub fn validate_request(&self, request: &ModelRequest) -> Result<(), ProviderError> {
        request.validate()?;
        if request.model != self.model
            || request.reasoning_effort != ModelReasoningEffort::Unspecified
            || !request.instructions.is_empty()
            || request.continuation_mode != ModelContinuationMode::ProviderRetained
            || request.continuation.is_some()
            || request.native_approved_outcome_hash().is_some()
            || !request.builtin_tools.is_empty()
            || request.output_schema.is_some()
            || request.maximum_builtin_tool_calls.is_some()
            || request.reasoning_summary != ModelReasoningSummaryRequest::Disabled
            || request
                .maximum_output_tokens
                .is_none_or(|tokens| tokens == 0 || tokens > self.maximum_output_tokens)
            || request.input.is_empty()
            || request.input.iter().any(|block| {
                !matches!(
                    block,
                    ModelInputBlock::Text { .. } | ModelInputBlock::Json { .. }
                )
            })
            || request.conservative_egress_bytes() > self.maximum_input_bytes
        {
            return Err(ProviderError::Unsupported);
        }
        let mut request_tools = request.tools.clone();
        request_tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
        if request_tools != self.tools {
            return Err(ProviderError::Unsupported);
        }
        Ok(())
    }

    /// Computes the canonical 64-character lowercase hex SHA-256 input digest
    /// binding the adapter profile, frozen registration, model, Fixed Broker
    /// surface, and unavailable-marker request blocks for one-use interactive
    /// grant verification.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] if serialization fails.
    pub fn canonical_input_digest(&self, request: &ModelRequest) -> Result<String, ProviderError> {
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/antigravity-acp-input/v1\0");
        for part in [
            AI_ANTIGRAVITY_ACP_PROFILE_ID,
            &self.fingerprint,
            &request.model,
        ] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part.as_bytes());
        }
        hasher.update((request.input.len() as u64).to_be_bytes());
        for block in &request.input {
            let encoded = serde_json::to_vec(block).map_err(|_| ProviderError::InvalidRequest)?;
            hasher.update((encoded.len() as u64).to_be_bytes());
            hasher.update(&encoded);
        }
        Ok(hex::encode(hasher.finalize()))
    }

    fn refresh_fingerprint(&mut self) {
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/antigravity-acp-registration/v1\0");
        for value in [
            AI_ANTIGRAVITY_ACP_PROFILE_ID,
            self.platform.as_str(),
            self.executable_path.to_str().unwrap_or_default(),
            &self.executable_sha256,
            &self.executable_version,
            &self.exact_version_output,
            self.execution_mode.as_str(),
            &self.isolated_os_user,
            self.os_lock_path.to_str().unwrap_or_default(),
            self.empty_cwd.to_str().unwrap_or_default(),
            &self.model,
            &self.bootstrap,
        ] {
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        }
        hasher.update((self.fixed_argv.len() as u64).to_be_bytes());
        for arg in &self.fixed_argv {
            hasher.update((arg.len() as u64).to_be_bytes());
            hasher.update(arg.as_bytes());
        }
        hasher.update((self.tools.len() as u64).to_be_bytes());
        for tool in &self.tools {
            hasher.update((tool.tool_id.len() as u64).to_be_bytes());
            hasher.update(tool.tool_id.as_bytes());
            hasher.update((tool.fingerprint.len() as u64).to_be_bytes());
            hasher.update(tool.fingerprint.as_bytes());
        }
        hasher.update(self.maximum_input_bytes.to_be_bytes());
        hasher.update(self.maximum_output_tokens.to_be_bytes());
        hasher.update(u64::from(self.maximum_model_calls).to_be_bytes());
        hasher.update((self.maximum_broker_calls as u64).to_be_bytes());
        hasher.update(
            self.resolved_entity_reference_delivery
                .map_or(0_u64, |d| d.as_millis() as u64)
                .to_be_bytes(),
        );
        if let Some(instance_id) = &self.provider_instance_id {
            hasher.update([1_u8]);
            hasher.update((instance_id.as_str().len() as u64).to_be_bytes());
            hasher.update(instance_id.as_str().as_bytes());
        } else {
            hasher.update([0_u8]);
        }
        self.fingerprint = hex::encode(hasher.finalize());
    }
}

pub(crate) fn validate_clean_absolute_path(path: &Path, field: &str) -> Result<(), ProviderError> {
    let Some(raw) = path.to_str() else {
        return Err(ProviderError::InvalidConfiguration(format!(
            "antigravity-acp {field} must be valid UTF-8"
        )));
    };
    if raw.is_empty()
        || raw.len() > 4096
        || raw.chars().any(char::is_control)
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
        return Err(ProviderError::InvalidConfiguration(format!(
            "antigravity-acp {field} must be a clean absolute path"
        )));
    }
    Ok(())
}

pub(crate) fn is_mutable_or_temp_path(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return true;
    };
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("/tmp/")
        || lower == "/tmp"
        || lower.starts_with("/var/tmp/")
        || lower == "/var/tmp"
        || lower.starts_with("/dev/shm/")
        || lower.contains("/.cache/")
        || lower.contains("/downloads/")
        || lower.contains("/self-update/")
        || lower.contains("/autoupdate/")
}

pub(crate) fn is_strict_semver(version: &str) -> bool {
    if version.len() > 32 {
        return false;
    }
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u32>().is_ok()
        })
}

pub(crate) fn validate_fixed_argv(argv: &[String]) -> Result<(), ProviderError> {
    if argv.is_empty() || argv.len() > 16 {
        return Err(ProviderError::InvalidConfiguration(
            "antigravity-acp fixed_argv must contain 1..=16 arguments".to_owned(),
        ));
    }
    for raw in argv {
        if raw.is_empty() || raw.len() > 128 || raw.chars().any(char::is_control) {
            return Err(ProviderError::InvalidConfiguration(
                "invalid antigravity-acp CLI argument".to_owned(),
            ));
        }
        let flag = raw.split_once('=').map_or(raw.as_str(), |(name, _)| name);
        let lower = flag.to_ascii_lowercase();
        let is_attached_short = lower
            .strip_prefix('-')
            .is_some_and(|rest| !rest.starts_with('-') && rest.len() > 1);
        if FORBIDDEN_CLI_FLAGS.contains(&lower.as_str())
            || FORBIDDEN_CLI_FLAG_PREFIXES
                .iter()
                .any(|prefix| lower.starts_with(prefix))
            || is_attached_short
        {
            return Err(ProviderError::InvalidConfiguration(
                "disallowed antigravity-acp CLI flag".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn derive_user_lock_path(os_lock_dir: &Path, isolated_os_user: &str) -> PathBuf {
    os_lock_dir.join(format!("antigravity-acp-user-{isolated_os_user}.lock"))
}

fn is_direct_world_writable_temp_root(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return true;
    };
    let normalized = raw.trim_end_matches('/');
    let lower = normalized.to_ascii_lowercase();
    matches!(lower.as_str(), "" | "/tmp" | "/var/tmp" | "/dev/shm")
}

fn validate_isolated_os_user(user: &str) -> Result<(), ProviderError> {
    if user.is_empty()
        || user.len() > 64
        || user.eq_ignore_ascii_case("root")
        || user == "0"
        || !user.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
        || !user
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
    {
        return Err(ProviderError::InvalidConfiguration(
            "invalid antigravity-acp isolated_os_user".to_owned(),
        ));
    }
    Ok(())
}
