//! Local-CLI AI harness control-plane drivers and optional transcript usage
//! scanner for [`graphql_orm_ai`] (ADR-0016 Phase 3).
//!
//! This companion crate depends strictly on `graphql-orm-ai`'s public Phase 1
//! contracts (`graphql-orm-ai-harnesses -> graphql-orm-ai`) so headless
//! API-only consumers of `graphql-orm-ai` do not pull in local CLI probing,
//! OAuth interaction helpers, fixed-argv self-updater execution, or optional
//! local transcript scanning.
//!
//! # Security boundaries
//!
//! - Every operation on [`LocalHarnessControlPlaneHost`] enforces
//!   [`graphql_orm_ai::AiHarnessControlPlaneAccessPolicy`] directly as defense
//!   in depth (failing closed with [`graphql_orm_ai::DenyAllAiHarnessControlPlaneAccessPolicy`]
//!   by default).
//! - Discovery, model/option catalogs, and update advisories are informational
//!   only and grant zero execution, egress, approval, or tool authority.
//! - Raw OAuth tokens, refresh tokens, API keys, session cookies, and callback
//!   codes are never stored in the ORM database or returned by any view.
//! - Reviewed updates accept no user-supplied command or arguments, verify on
//!   disk that the updater executable is a real regular non-symlink,
//!   non-world-writable file in a non-world-writable directory, execute without
//!   a shell under bounded timeouts, serialize per-instance via
//!   [`graphql_orm_ai::AiHarnessInstanceLockRegistry`], and re-verify version
//!   and binary SHA-256 before reporting success.
//! - Local transcript scanning lives behind the deferred opt-in
//!   `local-transcript-scan` Cargo feature (off by default) and requires
//!   explicit [`graphql_orm_ai::AiHarnessUsageAccess::Allowed`] consent.

#[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "mssql")))]
compile_error!(
    "enable one graphql-orm-ai-harnesses persistence backend (sqlite, postgres, or mssql)"
);

#[cfg(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "mssql"),
    all(feature = "postgres", feature = "mssql")
))]
compile_error!(
    "graphql-orm-ai-harnesses requires exactly one persistence backend feature (sqlite, postgres, or mssql)"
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
    LocalHarnessDriverRegistry,
};
pub use drivers::{
    AntigravityHarnessDriver, ClaudeCodeHarnessDriver, CodexHarnessDriver, GrokAcpHarnessDriver,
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
    TranscriptScanReport, scan_local_transcripts,
};

/// Common imports for hosts integrating local-CLI harness drivers.
pub mod prelude {
    pub use crate::{
        AiHarnessCommandLimits, AiHarnessCommandOutput, AiHarnessCommandRequest,
        AiHarnessCommandRunner, AiHarnessInstanceConfig, AntigravityHarnessDriver,
        ClaudeCodeHarnessDriver, CodexHarnessDriver, GrokAcpHarnessDriver,
        LocalHarnessControlPlaneHost, LocalHarnessControlPlaneHostBuilder, LocalHarnessDriver,
        LocalHarnessDriverRegistry, TokioHarnessCommandRunner,
    };
    #[cfg(feature = "local-transcript-scan")]
    pub use crate::{
        ExternalHarnessUsageRecord, TranscriptScanLimits, TranscriptScanReport,
        scan_local_transcripts,
    };
}
