//! Reviewed bootstrap instructions and closed process launch profiles.

use sha2::{Digest, Sha256};

use super::constants::{
    CODE_MODE_HOST_FEATURE, DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES,
    MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS, MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES,
};
use crate::ProviderError;

/// Static deployment-owned instructions installed when a retained Codex
/// thread is created.
///
/// This proof is deliberately separate from [`ModelRequest::instructions`](crate::ModelRequest::instructions).
/// A retained thread accepts no request-local instructions: browser input,
/// route context, secrets, resolver output, and model-authored text therefore
/// cannot be smuggled into the privileged developer-instruction channel. The
/// exact bounded text is fingerprinted into the immutable provider
/// registration and is rechecked at empty-thread creation, first activation,
/// and every resume.
#[derive(Clone, PartialEq, Eq)]
pub struct AiCodexAppServerBootstrapInstructions {
    pub(super) blocks: Vec<String>,
    fingerprint: String,
}

impl std::fmt::Debug for AiCodexAppServerBootstrapInstructions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerBootstrapInstructions")
            .field("blocks", &"<protected-static-configuration>")
            .field("block_count", &self.blocks.len())
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

impl AiCodexAppServerBootstrapInstructions {
    /// Creates a disabled bootstrap with no developer instructions.
    pub fn disabled() -> Self {
        Self::from_blocks(Vec::new()).expect("an empty static bootstrap is valid")
    }

    /// Creates one bounded bootstrap from compile-time static host text.
    ///
    /// The static lifetime makes the intended trust boundary explicit. Hosts
    /// must keep only reusable deployment policy here; per-user or per-request
    /// data belongs in ordinary model input and application-tool results.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an empty block,
    /// control characters other than tab/newline, excessive block count, or
    /// an aggregate size above 64 KiB.
    pub fn from_static(blocks: &'static [&'static str]) -> Result<Self, ProviderError> {
        Self::from_blocks(blocks.iter().map(|value| (*value).to_owned()).collect())
    }

    pub(super) fn from_blocks(blocks: Vec<String>) -> Result<Self, ProviderError> {
        let total_bytes = blocks.iter().try_fold(0_usize, |total, block| {
            total
                .checked_add(block.len())
                .ok_or(ProviderError::InvalidConfiguration(
                    "Codex bootstrap instructions are too large".to_owned(),
                ))
        })?;
        if blocks.len() > MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS
            || total_bytes > MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES
            || blocks.iter().any(|block| {
                block.trim().is_empty()
                    || block
                        .chars()
                        .any(|value| value.is_control() && !matches!(value, '\n' | '\t'))
            })
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex bootstrap instructions".to_owned(),
            ));
        }
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/codex-app-server-bootstrap/v1\0");
        for block in &blocks {
            hasher.update((block.len() as u64).to_be_bytes());
            hasher.update(block.as_bytes());
        }
        Ok(Self {
            blocks,
            fingerprint: hex::encode(hasher.finalize()),
        })
    }

    /// Stable content fingerprint included in the registration identity.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Whether the retained thread has no static developer instructions.
    pub fn is_disabled(&self) -> bool {
        self.blocks.is_empty()
    }

    pub(super) fn joined(&self) -> Option<String> {
        (!self.blocks.is_empty()).then(|| self.blocks.join("\n\n"))
    }
}

impl Default for AiCodexAppServerBootstrapInstructions {
    fn default() -> Self {
        Self::disabled()
    }
}

/// Tool-delivery mode declared by the reviewed Codex model catalogue.
///
/// The declaration is deployment evidence bound to the exact executable
/// digest and model registration. It is not selected by the model or a
/// request. Codex models declared as Code Mode-only cannot safely advertise
/// direct dynamic tools when the Code Mode host is unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiCodexAppServerModelToolMode {
    /// Ordinary Responses function tools are model-visible directly.
    Direct,
    /// The model prefers Code Mode but may fall back to direct tools.
    CodeMode,
    /// The model exposes tools only through Code Mode.
    CodeModeOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AiCodexAppServerLaunchProfileKind {
    StrictTextOnlyV1,
    ExperimentalDynamicToolsOnlyV1,
}

/// Closed Codex app-server launch and thread-isolation contract.
///
/// The dynamic-tools-only profile fixes the reviewed CLI feature disables,
/// supplies an empty environment list for every dynamic thread/turn, disables
/// ordinary utility tools and hosted search by default in thread
/// configuration, and requires an isolated configuration home. The process factory remains
/// responsible for applying the returned argument vector and operating-system
/// sandbox exactly; it cannot substitute a broader profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerLaunchProfile {
    kind: AiCodexAppServerLaunchProfileKind,
    web_search: bool,
}

impl AiCodexAppServerLaunchProfile {
    /// Strict protocol profile for tool-free text turns.
    pub const fn strict_text_only_v1() -> Self {
        Self {
            kind: AiCodexAppServerLaunchProfileKind::StrictTextOnlyV1,
            web_search: false,
        }
    }

    /// Creates the experimental dynamic-tools-only profile for a direct-tool
    /// model registration.
    ///
    /// Code Mode and Code Mode-only catalogue declarations are rejected
    /// because disabling the native Code Mode surface makes their direct
    /// dynamic-tool availability unreliable or impossible.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the reviewed
    /// model catalogue declares [`AiCodexAppServerModelToolMode::Direct`].
    pub fn experimental_dynamic_tools_only_v1(
        model_tool_mode: AiCodexAppServerModelToolMode,
    ) -> Result<Self, ProviderError> {
        if model_tool_mode != AiCodexAppServerModelToolMode::Direct {
            return Err(ProviderError::InvalidConfiguration(
                "Codex dynamic-tools-only profile requires a direct-tool model".to_owned(),
            ));
        }
        Ok(Self {
            kind: AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1,
            web_search: false,
        })
    }

    /// Enables or disables native provider-hosted web search for this profile.
    ///
    /// Search is disabled by default. Enabling it changes the immutable
    /// registration identity, removes only the `standalone_web_search`
    /// process disable, and permits one request-authorized web-search policy
    /// to be projected into the closed thread configuration. It does not
    /// enable shell, browser control, MCP, files, or another native surface.
    #[must_use]
    pub const fn with_web_search(mut self, enabled: bool) -> Self {
        self.web_search = enabled;
        self
    }

    /// Exact CLI arguments following the reviewed Codex executable path.
    ///
    /// The dynamic profile deliberately disables every native execution,
    /// browser, connector, collaboration, image, plugin, and interactive tool
    /// feature it relies on being absent. Hosted search remains in that list
    /// unless [`Self::with_web_search`] enables its sole exception. Codex 0.148.0 is
    /// the measured exception for the internal `code_mode_host` process gate:
    /// disabling that one gate suppresses direct `dynamicToolCall` delivery,
    /// so it remains available at process launch while Code Mode, Code
    /// Mode-only routing, and the host itself remain false in the closed
    /// per-thread configuration. The factory must also clear the environment,
    /// use a private configuration home containing no project configuration
    /// or MCP servers, use an empty working directory, and apply its reviewed
    /// external sandbox.
    #[must_use]
    pub fn codex_arguments(self) -> Vec<&'static str> {
        let mut arguments = vec!["app-server", "--stdio", "--strict-config"];
        if self.supports_experimental_dynamic_tools() {
            for feature in DYNAMIC_TOOLS_ONLY_DISABLED_FEATURES {
                // Codex 0.148.0 suppresses direct `dynamicToolCall` delivery
                // when this process-level feature gate is disabled. The
                // per-thread configuration below still sets it false beside
                // Code Mode and every model-native tool surface.
                if *feature == CODE_MODE_HOST_FEATURE {
                    continue;
                }
                if *feature == "standalone_web_search" && self.web_search {
                    continue;
                }
                arguments.extend(["--disable", *feature]);
            }
        }
        arguments
    }

    /// Whether this closed profile supports the experimental dynamic-tool
    /// protocol without native execution tools.
    pub const fn supports_experimental_dynamic_tools(self) -> bool {
        matches!(
            self.kind,
            AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1
        )
    }

    /// Whether this profile admits request-authorized native web search.
    pub const fn web_search_enabled(self) -> bool {
        self.web_search
    }

    /// Whether the process must use a private configuration home containing
    /// only the minimum provider authentication material.
    pub const fn requires_isolated_configuration_home(self) -> bool {
        true
    }

    pub(super) fn identity_label(self) -> &'static str {
        match (self.kind, self.web_search) {
            (AiCodexAppServerLaunchProfileKind::StrictTextOnlyV1, false) => "strict-text-only-v1",
            (AiCodexAppServerLaunchProfileKind::StrictTextOnlyV1, true) => {
                "strict-text-only-v1-web-search"
            }
            (AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1, false) => {
                "experimental-dynamic-tools-only-v1"
            }
            (AiCodexAppServerLaunchProfileKind::ExperimentalDynamicToolsOnlyV1, true) => {
                "experimental-dynamic-tools-only-v1-web-search"
            }
        }
    }
}
