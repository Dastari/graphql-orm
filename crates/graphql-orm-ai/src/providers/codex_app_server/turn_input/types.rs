use std::sync::Arc;

use super::super::registration::AiCodexAppServerBootstrapInstructions;
#[cfg(doc)]
use crate::ModelRequest;
use crate::{ModelReasoningEffort, ModelToolDefinition, ModelWebSearchDomainPolicy, ProviderError};

/// Exact request-authorized native web-search settings for one app-server turn.
///
/// This value is derived from [`ModelRequest::builtin_tools`] and its shared
/// built-in call ceiling. Consumers cannot use it to authorize search without
/// the ordinary request egress and budget proofs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerWebSearchTurnConfig {
    pub(in super::super) domain_policy: ModelWebSearchDomainPolicy,
    pub(in super::super) maximum_calls: u64,
}

impl AiCodexAppServerWebSearchTurnConfig {
    /// Exact host-authored public-web or allow-domain policy.
    pub const fn domain_policy(&self) -> &ModelWebSearchDomainPolicy {
        &self.domain_policy
    }

    /// Maximum native web-search item lifecycles admitted for the turn.
    pub const fn maximum_calls(&self) -> u64 {
        self.maximum_calls
    }
}

/// Bounded text and optional native-search input for one fresh app-server turn.
///
/// Static tools and SDK-derived retained images are admitted only through their owning
/// coordinator paths. This type accepts no arbitrary image URL/path, shell, environment,
/// browser, MCP, app, credential or generic JSON-RPC field.
#[derive(Clone, PartialEq)]
pub struct AiCodexAppServerTurnInput {
    pub(in super::super) model: String,
    pub(in super::super) instructions: Vec<String>,
    pub(in super::super) retained_bootstrap_fingerprint: Option<String>,
    pub(in super::super) input: Vec<String>,
    pub(in super::super) tool_images: Vec<crate::AiResolvedToolImage>,
    pub(in super::super) source_delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
    pub(in super::super) tools: Vec<ModelToolDefinition>,
    pub(in super::super) web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    pub(in super::super) reasoning_effort: ModelReasoningEffort,
    pub(in super::super) maximum_output_tokens: u64,
    pub(in super::super) readiness_probe_tool_id: Option<String>,
}

impl std::fmt::Debug for AiCodexAppServerTurnInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerTurnInput")
            .field("model", &self.model)
            .field("instructions", &"<protected>")
            .field("instruction_count", &self.instructions.len())
            .field(
                "retained_bootstrap_fingerprint",
                &self.retained_bootstrap_fingerprint,
            )
            .field("input", &"<protected>")
            .field("input_count", &self.input.len())
            .field("tool_count", &self.tools.len())
            .field("web_search", &self.web_search)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("maximum_output_tokens", &self.maximum_output_tokens)
            .field("readiness_probe", &self.readiness_probe_tool_id.is_some())
            .finish()
    }
}

impl AiCodexAppServerTurnInput {
    /// Creates one bounded text-only fresh turn.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] for an invalid model, empty or
    /// oversized input, excessive instructions, NUL data, or a zero output
    /// ceiling.
    pub(crate) fn new(
        model: impl Into<String>,
        instructions: Vec<String>,
        input: Vec<String>,
        reasoning_effort: ModelReasoningEffort,
        maximum_output_tokens: u64,
    ) -> Result<Self, ProviderError> {
        let turn = Self {
            model: model.into(),
            instructions,
            retained_bootstrap_fingerprint: None,
            input,
            tool_images: Vec::new(),
            source_delivery: None,
            tools: Vec::new(),
            web_search: None,
            reasoning_effort,
            maximum_output_tokens,
            readiness_probe_tool_id: None,
        };
        turn.validate()?;
        Ok(turn)
    }

    /// Creates one retained dynamic-tool turn for a host-owned readiness
    /// probe.
    ///
    /// The input is bound to the exact bootstrap instructions and complete
    /// dynamic-tool set that the host supplied when it created the empty
    /// retained thread. This constructor adds no provider, process, tool
    /// execution, egress, or application authority; the host remains
    /// responsible for running the probe in its reviewed sandbox and for
    /// returning no application data.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when the model, prompt,
    /// tools, bootstrap binding, reasoning effort, or output ceiling cannot
    /// form a valid retained dynamic-tool turn.
    pub fn retained_dynamic_tool_readiness_probe(
        model: impl Into<String>,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
        prompt: impl Into<String>,
        tools: Vec<ModelToolDefinition>,
        readiness_tool_id: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        maximum_output_tokens: u64,
    ) -> Result<Self, ProviderError> {
        if tools.is_empty() {
            return Err(ProviderError::InvalidRequest);
        }
        let readiness_tool_id = readiness_tool_id.into();
        if !tools.iter().any(|tool| tool.tool_id == readiness_tool_id) {
            return Err(ProviderError::InvalidRequest);
        }
        let mut turn = Self::new(
            model,
            bootstrap.blocks.clone(),
            vec![prompt.into()],
            reasoning_effort,
            maximum_output_tokens,
        )?;
        turn.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        turn.tools = tools;
        turn.readiness_probe_tool_id = Some(readiness_tool_id);
        turn.validate()?;
        Ok(turn)
    }

    /// Exact server-selected model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Trusted runtime instructions.
    pub fn instructions(&self) -> &[String] {
        &self.instructions
    }

    /// Bounded text input blocks.
    pub fn input(&self) -> &[String] {
        &self.input
    }

    /// Exact reviewed application-tool definitions for this turn.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    /// Request-authorized native web-search configuration, when supplied.
    pub fn web_search(&self) -> Option<&AiCodexAppServerWebSearchTurnConfig> {
        self.web_search.as_ref()
    }

    /// Exact validated reasoning-effort selection for this turn.
    pub const fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.reasoning_effort
    }

    /// Requested output-token ceiling.
    pub const fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }
}
