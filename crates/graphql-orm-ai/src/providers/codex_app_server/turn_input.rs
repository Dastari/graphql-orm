use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};

use super::constants::{
    MAXIMUM_FRAME_BYTES, MAXIMUM_TEXT_BLOCKS, MAXIMUM_TEXT_BYTES, valid_identifier,
};
use super::process::AiCodexAppServerLaunchedProcess;
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::registration::AiCodexAppServerBootstrapInstructions;
use crate::entity_references::{entity_reference_unavailable_marker, is_entity_reference_envelope};
use crate::{
    ModelBuiltinTool, ModelContinuationMode, ModelInputBlock, ModelReasoningEffort,
    ModelReasoningSummaryRequest, ModelRequest, ModelToolDefinition, ModelWebSearchDomainPolicy,
    ProviderError, ProviderRequestContext,
};

/// Exact request-authorized native web-search settings for one app-server turn.
///
/// This value is derived from [`ModelRequest::builtin_tools`] and its shared
/// built-in call ceiling. Consumers cannot use it to authorize search without
/// the ordinary request egress and budget proofs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCodexAppServerWebSearchTurnConfig {
    pub(super) domain_policy: ModelWebSearchDomainPolicy,
    pub(super) maximum_calls: u64,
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
    pub(super) model: String,
    pub(super) instructions: Vec<String>,
    pub(super) retained_bootstrap_fingerprint: Option<String>,
    pub(super) input: Vec<String>,
    pub(super) tool_images: Vec<crate::AiResolvedToolImage>,
    pub(super) source_delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
    pub(super) tools: Vec<ModelToolDefinition>,
    pub(super) web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    pub(super) reasoning_effort: ModelReasoningEffort,
    pub(super) maximum_output_tokens: u64,
    pub(super) readiness_probe_tool_id: Option<String>,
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

    pub(super) fn with_tool_result_context(
        mut self,
        context: &ProviderRequestContext,
    ) -> Result<Self, ProviderError> {
        self.tool_images = context.retained_tool_result_images().to_vec();
        {
            self.source_delivery = context.tool_source_delivery_check();
        }
        self.protocol_input()?;
        self.validate()?;
        Ok(self)
    }
    /// Revalidates original protected tool/image sources after process-pool queueing and
    /// immediately before actual `turn/start` transport. It never executes the original tool,
    /// renews action evidence or relies on a retained positive grant decision.
    ///
    /// # Errors
    /// Returns a safe error for unavailable/expired/revoked/cancelled historical sources.
    pub async fn authorize_tool_source_delivery(&self) -> Result<(), ProviderError> {
        if let Some(delivery) = &self.source_delivery {
            delivery.authorize().await?;
        }
        Ok(())
    }
    pub(super) fn protocol_input(&self) -> Result<Vec<Value>, ProviderError> {
        let mut input = self
            .input
            .iter()
            .map(|text| json!({"type":"text","text":text}))
            .collect::<Vec<_>>();
        for image in &self.tool_images {
            input.push(json!({"type":"text","text":serde_json::to_string(&json!({"capturedObservation":true,"capturedAtMs":image.reference().captured_at_ms(),"actionExpiresAtMs":image.reference().action_expires_at_ms(),"retainedUntilMs":image.reference().retained_until_ms(),"actionEvidenceRenewed":false,"currentFieldDescribesOriginalCaptureOnly":true})).map_err(|_|ProviderError::ToolSourceUnavailable)?}));
            input.push(json!({"type":"image","url":format!("data:{};base64,{}",image.reference().mime(),base64::engine::general_purpose::STANDARD.encode(image.bytes()))}));
        }
        if self.tool_images.len() > 4
            || serde_json::to_vec(&input)
                .map_err(|_| ProviderError::ToolSourceUnavailable)?
                .len()
                > MAXIMUM_FRAME_BYTES.saturating_sub(4096)
        {
            return Err(ProviderError::ToolSourceUnavailable);
        }
        Ok(input)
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

    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        let text_bytes = self
            .instructions
            .iter()
            .chain(&self.input)
            .try_fold(0_usize, |total, value| total.checked_add(value.len()))
            .ok_or(ProviderError::InvalidRequest)?;
        if !valid_identifier(&self.model)
            || self.instructions.len() > 32
            || self.input.is_empty()
            || self.input.len() > MAXIMUM_TEXT_BLOCKS
            || self.tools.len() > 128
            || text_bytes > MAXIMUM_TEXT_BYTES
            || self
                .instructions
                .iter()
                .chain(&self.input)
                .any(|value| value.contains('\0'))
            || self.maximum_output_tokens == 0
            || self.maximum_output_tokens > u64::from(u32::MAX)
            || self.web_search.as_ref().is_some_and(|search| {
                search.maximum_calls == 0
                    || !matches!(
                        search.domain_policy,
                        ModelWebSearchDomainPolicy::PublicWeb
                            | ModelWebSearchDomainPolicy::AllowedDomains { .. }
                    )
            })
        {
            return Err(ProviderError::InvalidRequest);
        }
        if let Some(fingerprint) = &self.retained_bootstrap_fingerprint {
            let bootstrap =
                AiCodexAppServerBootstrapInstructions::from_blocks(self.instructions.clone())
                    .map_err(|_| ProviderError::InvalidRequest)?;
            if !crate::valid_sha256(fingerprint) || bootstrap.fingerprint() != fingerprint {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if self
            .readiness_probe_tool_id
            .as_ref()
            .is_some_and(|tool_id| {
                self.retained_bootstrap_fingerprint.is_none()
                    || !self.tools.iter().any(|tool| tool.tool_id == *tool_id)
            })
        {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(())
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

    pub(super) fn try_from_model_request(request: ModelRequest) -> Result<Self, ProviderError> {
        Self::try_from_tool_free_request(request, ModelContinuationMode::StatelessReplay)
    }

    pub(super) fn try_from_retained_model_request(
        request: ModelRequest,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
    ) -> Result<Self, ProviderError> {
        let request = retained_request_with_bootstrap(request, bootstrap)?;
        let mut input =
            Self::try_from_tool_free_request(request, ModelContinuationMode::ProviderRetained)?;
        input.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        input.validate()?;
        Ok(input)
    }

    pub(super) fn try_from_tool_free_request(
        request: ModelRequest,
        expected_mode: ModelContinuationMode,
    ) -> Result<Self, ProviderError> {
        request.validate()?;
        let web_search = codex_web_search_turn_config(&request)?;
        if request.continuation.is_some()
            || request.continuation_mode != expected_mode
            || !request.tools.is_empty()
            || request.reasoning_summary != ModelReasoningSummaryRequest::Disabled
            || request.output_schema.is_some()
        {
            return Err(ProviderError::Unsupported);
        }
        let input = request
            .input
            .into_iter()
            .map(|block| match block {
                ModelInputBlock::Text { text } => Ok(text),
                ModelInputBlock::Json { value } => {
                    let marker = entity_reference_unavailable_marker(&value)
                        .ok_or(ProviderError::Unsupported)?;
                    serde_json::to_string(&marker).map_err(|_| ProviderError::InvalidRequest)
                }
                ModelInputBlock::ToolResult { .. } | ModelInputBlock::Attachment { .. } => {
                    Err(ProviderError::Unsupported)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut turn = Self::new(
            request.model,
            request.instructions,
            input,
            request.reasoning_effort,
            request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?,
        )?;
        turn.web_search = web_search;
        turn.validate()?;
        Ok(turn)
    }

    pub(super) fn try_from_dynamic_request(request: ModelRequest) -> Result<Self, ProviderError> {
        request.validate()?;
        let web_search = codex_web_search_turn_config(&request)?;
        if request.tools.is_empty()
            || (request.continuation.is_some() && request.native_approved_outcome_hash().is_none())
            || request.continuation_mode != ModelContinuationMode::ProviderRetained
            || request.reasoning_summary != ModelReasoningSummaryRequest::Disabled
            || request.output_schema.is_some()
        {
            return Err(ProviderError::Unsupported);
        }
        let input = request
            .input
            .iter()
            .map(|block| match block {
                ModelInputBlock::Text { text } => Ok(text.clone()),
                ModelInputBlock::Json { value } => {
                    let marker = entity_reference_unavailable_marker(value);
                    serde_json::to_string(marker.as_ref().unwrap_or(value))
                        .map_err(|_| ProviderError::InvalidRequest)
                }
                ModelInputBlock::ToolResult { .. } | ModelInputBlock::Attachment { .. } => {
                    Err(ProviderError::Unsupported)
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut turn = Self::new(
            request.model,
            request.instructions,
            input,
            request.reasoning_effort,
            request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?,
        )?;
        turn.tools = request.tools;
        turn.web_search = web_search;
        turn.validate()?;
        Ok(turn)
    }

    pub(super) fn try_from_retained_dynamic_request(
        request: ModelRequest,
        bootstrap: &AiCodexAppServerBootstrapInstructions,
    ) -> Result<Self, ProviderError> {
        let request = retained_request_with_bootstrap(request, bootstrap)?;
        let mut input = Self::try_from_dynamic_request(request)?;
        input.retained_bootstrap_fingerprint = Some(bootstrap.fingerprint().to_owned());
        input.validate()?;
        Ok(input)
    }

    pub(super) fn instruction_fingerprint(&self) -> Result<String, ProviderError> {
        Ok(
            AiCodexAppServerBootstrapInstructions::from_blocks(self.instructions.clone())?
                .fingerprint()
                .to_owned(),
        )
    }
}

/// One Codex turn scoped to the current provider dispatch.
///
/// The ordinary turn input holds unavailable markers. The one-use reference
/// delivery borrows the dispatch's resolutions for this call only. A process
/// cannot keep the resolutions in its event stream or encode them into a frame
/// to write later.
pub struct AiCodexAppServerDispatchTurn<'a> {
    pub(super) input: AiCodexAppServerTurnInput,
    pub(super) delivery: Option<CodexReferenceDelivery<'a>>,
    pub(super) process: Option<&'a AiCodexAppServerLaunchedProcess>,
}

impl std::fmt::Debug for AiCodexAppServerDispatchTurn<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerDispatchTurn")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl AiCodexAppServerDispatchTurn<'_> {
    /// Returns the ordinary turn for thread setup and admission.
    /// Its entity-reference input blocks contain unavailable markers.
    pub const fn input(&self) -> &AiCodexAppServerTurnInput {
        &self.input
    }
}

impl From<AiCodexAppServerTurnInput> for AiCodexAppServerDispatchTurn<'_> {
    fn from(input: AiCodexAppServerTurnInput) -> Self {
        Self {
            input,
            delivery: None,
            process: None,
        }
    }
}

pub(super) struct CodexReferenceDelivery<'a> {
    pub(super) references: &'a crate::ModelDispatchReferences,
    pub(super) markers: Vec<(usize, Value)>,
    pub(super) deadline: std::time::Instant,
}

impl<'a> CodexReferenceDelivery<'a> {
    pub(super) fn new(
        request: &ModelRequest,
        references: &'a crate::ModelDispatchReferences,
        maximum_age: Option<Duration>,
    ) -> Option<Self> {
        let deadline = references.write_deadline(maximum_age?)?;
        let markers: Vec<_> = request
            .input
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                ModelInputBlock::Json { value } if is_entity_reference_envelope(value) => {
                    Some((index, value.clone()))
                }
                _ => None,
            })
            .collect();
        (!markers.is_empty()).then_some(Self {
            references,
            markers,
            deadline,
        })
    }

    pub(super) fn encode(
        self,
        actor: &AiCodexAppServerProtocolActor,
        input: &AiCodexAppServerTurnInput,
        marker_frame: &[u8],
    ) -> Result<Vec<u8>, ProviderError> {
        let mut frame: Value =
            serde_json::from_slice(marker_frame).map_err(|_| ProviderError::InvalidRequest)?;
        let mut text_bytes: usize = input
            .instructions
            .iter()
            .chain(&input.input)
            .map(String::len)
            .sum();
        for (index, marker) in self.markers {
            let resolved = serde_json::to_string(self.references.wire_json(&marker))
                .map_err(|_| ProviderError::InvalidRequest)?;
            text_bytes = text_bytes - input.input[index].len() + resolved.len();
            frame["params"]["input"][index]["text"] = Value::String(resolved);
        }
        if text_bytes > MAXIMUM_TEXT_BYTES
            || serde_json::to_vec(&frame["params"]["input"])
                .map_err(|_| ProviderError::InvalidRequest)?
                .len()
                > MAXIMUM_FRAME_BYTES.saturating_sub(4096)
        {
            return Err(ProviderError::InvalidRequest);
        }
        actor.encode(frame)
    }
}

pub(super) fn codex_web_search_turn_config(
    request: &ModelRequest,
) -> Result<Option<AiCodexAppServerWebSearchTurnConfig>, ProviderError> {
    match request.builtin_tools.as_slice() {
        [] => {
            if request.maximum_builtin_tool_calls.is_some() {
                Err(ProviderError::InvalidRequest)
            } else {
                Ok(None)
            }
        }
        [ModelBuiltinTool::WebSearch { domains }] => {
            if matches!(domains, ModelWebSearchDomainPolicy::BlockedDomains { .. }) {
                return Err(ProviderError::Unsupported);
            }
            Ok(Some(AiCodexAppServerWebSearchTurnConfig {
                domain_policy: domains.clone(),
                maximum_calls: request
                    .maximum_builtin_tool_calls
                    .ok_or(ProviderError::InvalidRequest)?,
            }))
        }
        _ => Err(ProviderError::Unsupported),
    }
}

pub(super) fn retained_request_with_bootstrap(
    mut request: ModelRequest,
    bootstrap: &AiCodexAppServerBootstrapInstructions,
) -> Result<ModelRequest, ProviderError> {
    if request.instructions.is_empty() {
        request.instructions = bootstrap.blocks.clone();
        return Ok(request);
    }
    if request.instructions == bootstrap.blocks {
        return Ok(request);
    }
    Err(ProviderError::Rejected)
}
