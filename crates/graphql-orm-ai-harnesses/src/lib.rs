//! Local-CLI AI harness control-plane drivers and optional transcript usage
//! scanner for [`graphql_orm_ai`] (ADR-0016 Phase 3).
//!
//! This companion crate depends strictly on `graphql-orm-ai`'s public Phase 1
//! contracts (`graphql-orm-ai-harnesses -> graphql-orm-ai`) so headless
//! API-only consumers of `graphql-orm-ai` do not pull in local CLI probing,
//! fixed-argv self-updater execution, or optional local transcript scanning.
//!
//! # Scope and honest capability boundaries (`0.3.0`)
//!
//! - **Implemented and verified against local CLIs**:
//!   - Executable discovery, `--version` probing, and install-origin
//!     classification (`NativeInstaller`, `Npm`, `Mise`,
//!     `SystemPackageManager`, `WrapperScript`, `ContainerImmutable`, `Unknown`).
//!   - Update advisories and reviewed fixed-argv self-updates using only
//!     `--help`-verified subcommands (`codex update`, `claude update`,
//!     `grok update`, and verified non-symlink `mise upgrade` installs).
//!   - Read-only account metadata inspection and 64-char hex SHA-256
//!     `credential_fingerprint` computation (plus read-only `codex login status`
//!     and `claude auth status --json`), and vendor-delegated sign-out
//!     (`codex logout`, `claude auth logout`, `grok logout`).
//!   - In-band quota caching and pooling via
//!     [`LocalHarnessControlPlaneHost::apply_in_band_quota_update`].
//!   - Deferred opt-in `local-transcript-scan` feature parsing real Claude Code
//!     and Codex JSONL transcript schemas with exact OpenAI cached-token math
//!     and caller-supplied `excluded_session_ids` deduplication (hosts must pass
//!     the provider session / Codex thread IDs already logged by
//!     `graphql-orm-ai`).
//! - **Fail-closed unsupported (never faked)**:
//!   - Interactive sign-in flows (`start_auth_flow`, `submit_auth_callback`,
//!     `submit_auth_credentials`) refuse as unsupported; this crate never writes
//!     to or truncates vendor credential stores.
//!   - Standalone CLI model catalog and standalone CLI quota probes refuse or
//!     report [`graphql_orm_ai::AiQuotaUnavailableReason::Unsupported`].
//!   - Antigravity (unverified CLI/account layout) fails closed on account
//!     status, auto-update, logout, and transcript scanning.
//!   - `Npm` installs remain manual-only display commands.

#[cfg(not(any(
    feature = "sqlite",
    feature = "postgres",
    feature = "postgres-hybrid-tls",
    feature = "_mssql"
)))]
compile_error!(
    "enable one graphql-orm-ai-harnesses persistence backend (sqlite, postgres, postgres-hybrid-tls, mssql, or mssql-rustls)"
);

#[cfg(all(
    feature = "_mssql",
    not(any(feature = "mssql", feature = "mssql-rustls"))
))]
compile_error!(
    "enable `mssql` or `mssql-rustls` on graphql-orm-ai-harnesses to select the SQL Server TLS implementation"
);

#[cfg(all(feature = "mssql", feature = "mssql-rustls"))]
compile_error!(
    "enable only one graphql-orm-ai-harnesses SQL Server TLS feature: either `mssql` (native TLS) or `mssql-rustls` (rustls)"
);

#[cfg(any(
    all(
        feature = "sqlite",
        any(feature = "postgres", feature = "postgres-hybrid-tls")
    ),
    all(feature = "sqlite", feature = "_mssql"),
    all(
        any(feature = "postgres", feature = "postgres-hybrid-tls"),
        feature = "_mssql"
    )
))]
compile_error!(
    "graphql-orm-ai-harnesses requires exactly one persistence backend feature (sqlite, postgres, postgres-hybrid-tls, mssql, or mssql-rustls)"
);

mod config;
mod driver;
mod drivers;
mod host;
mod process;
#[cfg(feature = "local-transcript-scan")]
mod transcript_scan;

pub use config::{
    AiHarnessCommandLimits, AiHarnessInstanceConfig, MAX_HARNESS_BINARY_HASH_BYTES,
    MAX_HARNESS_PROBE_TIMEOUT, MAX_HARNESS_STDERR_BYTES, MAX_HARNESS_STDOUT_BYTES,
    MAX_HARNESS_UPDATE_TIMEOUT, MIN_HARNESS_PROBE_TIMEOUT, MIN_HARNESS_UPDATE_TIMEOUT,
};
pub use driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
    LocalHarnessDriverRegistry, ReviewedCliCommands,
};
pub use drivers::{
    ANTIGRAVITY_REVIEWED_COMMANDS, AntigravityHarnessDriver, CLAUDE_CODE_REVIEWED_COMMANDS,
    CODEX_REVIEWED_COMMANDS, ClaudeCodeHarnessDriver, CodexHarnessDriver,
    GROK_ACP_REVIEWED_COMMANDS, GrokAcpHarnessDriver,
};
pub use graphql_orm_ai::{
    AiHarnessEnvironmentAllowlist, MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES,
    MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES, MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES,
    validate_harness_environment_entry, validate_harness_environment_variable_name,
};
pub use host::{LocalHarnessControlPlaneHost, LocalHarnessControlPlaneHostBuilder};
pub use process::{
    AiHarnessCommandOutput, AiHarnessCommandRequest, AiHarnessCommandRunner,
    TokioHarnessCommandRunner, detect_install_origin, sanitize_terminal_excerpt,
    sha256_file_bounded, sha256_hex, verify_executable_on_disk,
};
#[cfg(feature = "local-transcript-scan")]
pub use transcript_scan::{
    ExternalHarnessUsageRecord, MAX_TRANSCRIPT_SCAN_FILE_BYTES, MAX_TRANSCRIPT_SCAN_FILES,
    MAX_TRANSCRIPT_SCAN_LINES_PER_FILE, MAX_TRANSCRIPT_SCAN_RECORDS, TranscriptScanLimits,
    TranscriptScanReport,
};

/// Common imports for hosts integrating local-CLI harness drivers.
pub mod prelude {
    pub use crate::{
        AiHarnessCommandLimits, AiHarnessCommandOutput, AiHarnessCommandRequest,
        AiHarnessCommandRunner, AiHarnessEnvironmentAllowlist, AiHarnessInstanceConfig,
        AntigravityHarnessDriver, ClaudeCodeHarnessDriver, CodexHarnessDriver,
        GrokAcpHarnessDriver, LocalHarnessControlPlaneHost, LocalHarnessControlPlaneHostBuilder,
        LocalHarnessDriver, LocalHarnessDriverRegistry, ReviewedCliCommands,
        TokioHarnessCommandRunner,
    };
    #[cfg(feature = "local-transcript-scan")]
    pub use crate::{ExternalHarnessUsageRecord, TranscriptScanLimits, TranscriptScanReport};
}
