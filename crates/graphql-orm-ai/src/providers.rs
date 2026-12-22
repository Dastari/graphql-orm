//! Built-in provider adapter implementations.

mod mock;

#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-anthropic-core",
    feature = "provider-xai-core",
    feature = "provider-ollama-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
mod http;

#[cfg(any(
    test,
    feature = "provider-openai-core",
    feature = "provider-anthropic-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
mod sse;

#[cfg(any(
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core",
    feature = "provider-anthropic-core",
    feature = "provider-ollama-core"
))]
mod endpoint;

#[cfg(feature = "provider-anthropic-core")]
mod anthropic;

#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core"
))]
mod openai;

#[cfg(feature = "provider-openai-core")]
mod openai_webhooks;

#[cfg(feature = "provider-openai-compatible-core")]
mod openai_compatible;

#[cfg(feature = "provider-xai-core")]
mod xai;

#[cfg(feature = "provider-ollama-core")]
mod ollama;

#[cfg(feature = "provider-chat-completions-core")]
mod chat_completions;

#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "local-harness"
))]
#[cfg_attr(
    not(feature = "provider-codex-app-server"),
    allow(
        dead_code,
        reason = "each harness uses its own part of the shared rule"
    )
)]
pub(crate) mod harness_tolerance;

/// Refusals that provably left a stored session unused.
#[cfg(any(
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
mod admission;

#[cfg(feature = "provider-codex-app-server")]
mod codex_version_readiness;
#[cfg(feature = "provider-codex-app-server")]
pub use codex_version_readiness::{
    AiCodexAppServerSupportedVersions, AiCodexAppServerVersionObservation,
    AiCodexAppServerVersionReadiness,
};

#[cfg(feature = "provider-codex-app-server")]
mod codex_app_server;

#[cfg(all(test, feature = "provider-codex-app-server", feature = "sqlite"))]
pub(crate) use codex_app_server::tests::canonical_dynamic_tool_catalog;

#[cfg(all(test, feature = "sqlite", feature = "provider-openai-core"))]
pub(crate) use mock::MockBackgroundRetrievalFailure;
pub use mock::MockProvider;

#[cfg(feature = "provider-anthropic-core")]
pub use anthropic::{AnthropicProvider, AnthropicProviderConfig};

#[cfg(feature = "provider-chat-completions-core")]
pub use chat_completions::{
    ChatCompletionsCapabilities, ChatCompletionsProvider, ChatCompletionsProviderConfig,
};

#[cfg(feature = "provider-openai-core")]
pub use openai::{
    OpenAiFileDeletionService, OpenAiProvider, OpenAiProviderConfig, OpenAiStoredResponseDeletion,
    OpenAiStoredResponseDeletionService,
};

#[cfg(all(
    feature = "provider-openai-core",
    any(feature = "sqlite", feature = "postgres", feature = "_mssql")
))]
pub(crate) use openai_webhooks::webhook_receipt_identity;
#[cfg(feature = "provider-openai-core")]
pub use openai_webhooks::{
    OpenAiVerifiedWebhookEvent, OpenAiWebhookEventKind, OpenAiWebhookHeaders,
    OpenAiWebhookVerifier, OpenAiWebhookVerifierLimits,
};

#[cfg(feature = "provider-openai-compatible-core")]
pub use openai_compatible::{
    OpenAiCompatibleCapabilities, OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig,
};

#[cfg(feature = "provider-xai-core")]
pub use xai::{XAiProvider, XAiProviderConfig};

#[cfg(feature = "provider-ollama-core")]
pub use ollama::{OllamaProvider, OllamaProviderConfig};

#[cfg(feature = "provider-codex-app-server")]
pub use codex_app_server::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, AiCodexAppServerBootstrapInstructions,
    AiCodexAppServerInbound, AiCodexAppServerLaunchProfile, AiCodexAppServerLaunchedProcess,
    AiCodexAppServerModelToolMode, AiCodexAppServerProtocolActor, AiCodexAppServerProvider,
    AiCodexAppServerRegistration, AiCodexAppServerRunLimits, AiCodexAppServerRunPool,
    AiCodexAppServerRunProcess, AiCodexAppServerRunProcessFactory, AiCodexAppServerTurnDispatch,
    AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig, AiCodexAppServerWriter,
};

#[cfg(any(feature = "provider-grok-acp", feature = "provider-antigravity-acp"))]
mod acp;

#[cfg(feature = "provider-grok-acp")]
mod grok_acp;
#[cfg(feature = "provider-grok-acp")]
pub use grok_acp::{AiGrokAcpSdkBroker, AiGrokAcpSdkInbound, AiGrokAcpUsage};

#[cfg(feature = "provider-grok-acp")]
mod grok_acp_provider;
#[cfg(feature = "provider-grok-acp")]
pub use grok_acp_provider::{
    AiGrokAcpDeletionService, AiGrokAcpLaunchedProcess, AiGrokAcpProcessFactory,
    AiGrokAcpPromptInput, AiGrokAcpProvider, AiGrokAcpRegistration, AiGrokAcpRunProcess,
};

#[cfg(feature = "provider-grok-acp")]
mod grok_acp_wire;
#[cfg(feature = "provider-grok-acp")]
pub use grok_acp_wire::{AiGrokAcpWireProcess, AiGrokAcpWireTransport};

#[cfg(all(test, feature = "provider-grok-acp", feature = "sqlite"))]
pub(crate) use grok_acp_wire::tests::{ExecutorWireFactory, ReferenceWireFactory};

#[cfg(feature = "provider-claude-code")]
mod claude_code;
#[cfg(feature = "provider-claude-code")]
pub use claude_code::{AiClaudeCodeSdkBroker, AiClaudeCodeSdkInbound, AiClaudeCodeUsage};

#[cfg(feature = "provider-claude-code")]
mod claude_code_provider;
#[cfg(feature = "provider-claude-code")]
pub use claude_code_provider::{
    AiClaudeCodeDeletionService, AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess,
    AiClaudeCodeProcessFactory, AiClaudeCodePromptInput, AiClaudeCodeProvider,
    AiClaudeCodeRegistration, AiClaudeCodeRetainedSessions, AiClaudeCodeRunProcess,
    AiClaudeCodeSessionLaunch, AiClaudeCodeSupportedVersions, AiClaudeCodeVersionObservation,
    AiClaudeCodeVersionReadiness,
};

#[cfg(feature = "provider-claude-code")]
mod claude_code_wire;
#[cfg(feature = "provider-claude-code")]
pub use claude_code_wire::{AiClaudeCodeWireProcess, AiClaudeCodeWireTransport};

#[cfg(all(test, unix, feature = "provider-claude-code", feature = "sqlite"))]
pub(crate) use claude_code_provider::tests_retained_support as claude_retained_support;
#[cfg(all(test, feature = "provider-claude-code", feature = "sqlite"))]
pub(crate) use claude_code_wire::tests::{ClaudeExecutorWireFactory, ClaudeReferenceWireFactory};
#[cfg(all(test, feature = "provider-claude-code", feature = "sqlite"))]
pub(crate) use claude_code_wire::tests_support::{
    FakeClaudeTransport, ScriptedTransport, golden_assistant_text, golden_init_response,
    golden_result_success, golden_system_init, golden_user_replay,
};

#[cfg(feature = "provider-antigravity-acp")]
mod antigravity_acp;
#[cfg(all(
    test,
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "sqlite"
))]
pub(crate) use antigravity_acp::new_admitted_antigravity_provider_for_coexistence_test;
#[cfg(feature = "provider-antigravity-acp")]
pub use antigravity_acp::{
    AI_ANTIGRAVITY_ACP_PROFILE_ID, AiAntigravityAcpExecutionMode, AiAntigravityAcpPlatform,
    AiAntigravityAcpProvider, AiAntigravityAcpRegistration, AiAntigravityAcpReleaseManifestEntry,
    AiAntigravityAcpUsage, AiAntigravityInteractiveAuthorizer, AiAntigravityInteractiveGrant,
    AiAntigravityInteractiveGrantRequest, AiAntigravityInteractiveGrantService,
    AiAntigravityUiSessionHandle, AiAntigravityUiSessionObserver,
};
