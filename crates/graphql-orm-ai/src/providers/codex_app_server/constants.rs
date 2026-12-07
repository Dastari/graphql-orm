use std::time::Duration;

use crate::{
    AiProviderDispatchOutcome, AiProviderFailureCategory, ProviderError, ProviderEventStream,
};

pub(super) const MAXIMUM_PROCESSES: usize = 4_096;
pub(super) const MAXIMUM_TURNS_PER_RUN: u32 = 1_024;
pub(super) const MAXIMUM_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAXIMUM_TEXT_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAXIMUM_TEXT_BLOCKS: usize = 256;
pub(super) const MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS: usize = 16;
pub(super) const MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES: usize = 64 * 1024;
pub(super) const MAXIMUM_IDENTIFIER_BYTES: usize = 200;
pub(super) const MAXIMUM_VERSION_BYTES: usize = 200;
pub(super) const MAXIMUM_RUNTIME_WARNING_MESSAGE_BYTES: usize = 4 * 1024;
pub(super) const MAXIMUM_RUNTIME_WARNING_BYTES_PER_WINDOW: usize = 16 * 1024;
pub(super) const MAXIMUM_RUNTIME_WARNINGS_PER_WINDOW: usize = 8;
pub(super) const MAXIMUM_CAPABILITY_SESSION_BINDINGS: usize = 256;
pub(super) const MAXIMUM_WEB_SEARCH_RESULTS_PER_CALL: usize = 100;
pub(super) const MAXIMUM_WEB_SEARCH_RESULT_BYTES_PER_CALL: usize = 1024 * 1024;
pub(super) const MAXIMUM_WEB_SEARCH_FIELD_BYTES: usize = 64 * 1024;
pub(super) const THREAD_STATE_INDEX_PAGE_SIZE: usize = 100;
pub(super) const MAXIMUM_THREAD_STATE_INDEX_PAGES: usize = 512;
pub(super) const MAXIMUM_THREAD_STATE_INDEX_RECORDS: usize =
    THREAD_STATE_INDEX_PAGE_SIZE * MAXIMUM_THREAD_STATE_INDEX_PAGES;
pub(super) const MAXIMUM_TIMEOUT: Duration = Duration::from_secs(60 * 60);

pub(super) const ALL_THREAD_SOURCE_KINDS: [&str; 10] = [
    "cli",
    "vscode",
    "exec",
    "appServer",
    "subAgent",
    "subAgentReview",
    "subAgentCompact",
    "subAgentThreadSpawn",
    "subAgentOther",
    "unknown",
];

pub(super) fn provider_timeout_error() -> ProviderError {
    ProviderError::Classified(AiProviderFailureCategory::Timeout)
}

pub(super) fn codex_dispatch_outcome(
    result: Result<ProviderEventStream, ProviderError>,
) -> AiProviderDispatchOutcome {
    match result {
        Ok(stream) => AiProviderDispatchOutcome::Dispatched(stream),
        Err(
            error @ (ProviderError::CodexVersionRefused(_)
            | ProviderError::NewlyBoundTurnRejected(_)
            | ProviderError::RetainedTurnRejected(_)),
        ) => AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        Err(error) => AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error),
    }
}

pub(super) const OPTED_OUT_NOTIFICATION_METHODS: [&str; 8] = [
    "thread/status/changed",
    // Peer read-marker state, observed mid-turn on persistent threads on 0.165.0
    // and 0.166.0. It carries no turn settlement or execution authority.
    "thread/readState/changed",
    "thread/settings/updated",
    "thread/goal/cleared",
    "mcpServer/startupStatus/updated",
    "account/rateLimits/updated",
    // Account-status broadcasts are not execution authority. Suppression leaves
    // correlated authentication errors and failed turns authoritative.
    "account/updated",
    // Peer moderation classifier output, observed on 0.165.0 and 0.166.0. It is
    // not execution authority: a blocked turn still ends through turn/completed.
    // Suppression also keeps classifier detail out of the host.
    "turn/moderationMetadata",
];
pub(super) const REMOTE_CONTROL_STATUS_CHANGED: &str = "remoteControl/status/changed";
pub(super) const RUNTIME_WARNING: &str = "warning";
pub(super) const DEPRECATION_NOTICE: &str = "deprecationNotice";
pub(super) const THREAD_TOKEN_USAGE_UPDATED: &str = "thread/tokenUsage/updated";
pub(super) const CODE_MODE_HOST_FEATURE: &str = "code_mode_host";
/// Largest nested item timing the actor admits, in milliseconds since the Unix
/// epoch. The peer's values are display metadata, so a value outside the range
/// a JSON number can represent exactly is malformed rather than merely late.
pub(super) const MAXIMUM_ITEM_TIMING_MS: i64 = 9_007_199_254_740_991;

pub(super) const DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES: &[&str] = &[
    "apps",
    "auth_elicitation",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "code_mode",
    "code_mode_host",
    "code_mode_only",
    "computer_use",
    "current_time_reminder",
    "default_mode_request_user_input",
    "deferred_executor",
    "enable_mcp_apps",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "multi_agent",
    "plugins",
    "recommended_plugins",
    "remote_plugin",
    "request_permissions_tool",
    "shell_snapshot",
    "shell_tool",
    "skill_mcp_dependency_install",
    "skill_search",
    "standalone_web_search",
    "token_budget",
    "tool_call_mcp_elicitation",
    "tool_suggest",
    "unified_exec",
    "view_image",
    "workspace_dependencies",
];

/// Exact reviewed Codex app-server protocol contract supported by this
/// adapter.
pub const AI_CODEX_APP_SERVER_PROTOCOL_V2: &str = "app-server-v2";

pub(super) fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_IDENTIFIER_BYTES
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'/')
        })
}

pub(super) fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAXIMUM_VERSION_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
}

pub(super) fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && !value.bytes().any(|byte| byte.is_ascii_control())
}
