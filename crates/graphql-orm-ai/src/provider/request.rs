use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    ModelBuiltinTool, ModelReasoningEffort, ModelReasoningSummaryRequest, ModelToolDefinition,
    ProviderError, ProviderKind,
};

const MAXIMUM_PROVIDER_REQUEST_METADATA_BYTES: u64 = 64 * 1024 * 1024;
const MAXIMUM_STATELESS_TOOL_RESULTS: usize = 256;

/// Canonical model input block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelInputBlock {
    /// Text content.
    Text {
        /// Text value after policy/egress authorization.
        text: String,
    },
    /// Opaque attachment reference resolved by the adapter pipeline.
    Attachment {
        /// AI-owned attachment ID.
        attachment_id: String,
        /// Safe detected MIME type.
        mime: String,
        /// Exact verified attachment bytes.
        byte_count: u64,
        /// Exact lowercase SHA-256 of the released object.
        sha256: String,
    },
    /// Structured JSON content.
    Json {
        /// JSON value.
        value: serde_json::Value,
    },
    /// Exact result of a provider-requested application tool call.
    ToolResult {
        /// Provider call identifier emitted by the immediately preceding turn.
        call_id: String,
        /// Stable local tool identifier used for audit binding only.
        tool_id: String,
        /// Disclosure-validated, separately egress-authorized tool output.
        output: serde_json::Value,
    },
}

impl ModelInputBlock {
    /// Returns the canonical source reference for an attachment block.
    ///
    /// The versioned reference binds the attachment ID, verified byte count,
    /// detected MIME type, and content checksum without containing attachment
    /// plaintext. Hosts should place this exact value in the
    /// [`crate::AiDataSourceRef::reference`] authorized for the attachment's
    /// image/file capability.
    ///
    /// This helper derives a reference; it does not prove that the block was
    /// released, that its metadata is valid, or that egress was authorized.
    /// [`ModelRequest::validate`] and the provider boundary enforce those
    /// remaining checks.
    pub fn attachment_egress_reference(&self) -> Option<String> {
        match self {
            Self::Attachment {
                attachment_id,
                mime,
                byte_count,
                sha256,
            } => Some(format!("v1:{attachment_id}:{byte_count}:{mime}:{sha256}")),
            Self::Text { .. } | Self::Json { .. } | Self::ToolResult { .. } => None,
        }
    }
}

/// Explicit provider-retained or protected stateless conversation continuation.
///
/// A continuation is not an authorization proof. The next request still needs
/// fresh principal access, budget, and exact egress proofs. Provider adapters
/// may reject retained-response continuation unless deployment configuration
/// deliberately permits provider response storage. Stateless replay contains
/// protected content but still proves neither current access nor egress.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelContinuation {
    /// Continue from one exact provider response retained by the provider.
    ProviderResponse {
        /// Opaque provider response identifier.
        response_id: String,
    },
    /// Replay one exact bounded conversation without provider-retained state.
    StatelessConversation {
        /// Original trusted runtime instructions, replayed unchanged.
        instructions: Vec<String>,
        /// Exact user/assistant/tool history ending in an assistant tool-call
        /// message whose results are supplied in the request input.
        messages: Vec<ModelConversationMessage>,
    },
}

impl ModelContinuation {
    pub(crate) fn chain_reference(&self, input: &[ModelInputBlock]) -> Option<String> {
        match self {
            Self::ProviderResponse { response_id } => Some(response_id.clone()),
            Self::StatelessConversation { .. } => {
                // Bind the chain to entity-reference handles, never to what a
                // reference resolved to for some principal: the same history
                // resolves differently on each turn, and stored state holds
                // handles only. Without references this changes nothing.
                let mut canonical = self.clone();
                crate::entity_references::redact_model_continuation(&mut canonical);
                let mut input = input.to_vec();
                crate::entity_references::redact_model_blocks(&mut input);
                let encoded = serde_json::to_vec(&(&canonical, &input)).ok()?;
                let mut hasher = Sha256::new();
                hasher.update(b"graphql-orm-ai/stateless-continuation/v1\0");
                hasher.update(encoded);
                Some(format!("stateless:{}", hex::encode(hasher.finalize())))
            }
        }
    }
}

/// Continuation storage strategy selected by the trusted server-authored plan.
///
/// This is not a provider capability proof. Adapters still reject a mode they
/// do not implement, and every replay needs fresh budget and egress proofs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelContinuationMode {
    /// The provider retains the preceding response under an opaque ID.
    #[default]
    ProviderRetained,
    /// The runtime replays a complete protected, bounded conversation.
    StatelessReplay,
}

/// One assistant-requested tool call retained in stateless conversation state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelConversationToolCall {
    /// Runtime-normalized opaque call ID.
    pub call_id: String,
    /// Stable local tool ID.
    pub tool_id: String,
    /// Provider-facing function name from the exact reviewed definition.
    pub provider_name: String,
    /// Exact registered descriptor fingerprint.
    pub tool_fingerprint: String,
    /// Complete schema-validated arguments.
    pub arguments: serde_json::Value,
}

/// One message in a provider-independent stateless tool conversation.
///
/// The representation deliberately excludes hidden thinking, attachments,
/// provider built-ins, arbitrary roles, and model-authored system messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ModelConversationMessage {
    /// Initial user content. Stateless tool loops currently accept text/JSON
    /// only so an attachment cannot be replayed without exact reopening.
    User {
        /// Ordered bounded user input blocks.
        content: Vec<ModelInputBlock>,
    },
    /// Accumulated visible assistant content and exact application-tool calls.
    Assistant {
        /// Visible assistant text only; hidden thinking is never retained.
        content: String,
        /// Ordered exact tool requests from this turn.
        tool_calls: Vec<ModelConversationToolCall>,
    },
    /// One disclosure-validated tool result paired to the preceding assistant
    /// call by exact order and identity.
    Tool {
        /// Runtime-normalized opaque call ID.
        call_id: String,
        /// Stable local tool ID.
        tool_id: String,
        /// Provider-facing function name from the exact reviewed definition.
        provider_name: String,
        /// Disclosure-validated model-visible result.
        output: serde_json::Value,
    },
}

/// Provider-neutral request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelRequest {
    /// Provider model identifier.
    pub model: String,
    /// Trusted runtime instructions.
    pub instructions: Vec<String>,
    /// Bounded canonical context/input.
    pub input: Vec<ModelInputBlock>,
    /// Optional explicit continuation of the immediately preceding response.
    pub continuation: Option<ModelContinuation>,
    /// Server-selected continuation storage strategy.
    #[serde(default)]
    pub continuation_mode: ModelContinuationMode,
    /// Enabled custom tools already filtered by local policy.
    pub tools: Vec<ModelToolDefinition>,
    /// Enabled provider built-ins, each separately approved for egress.
    pub builtin_tools: Vec<ModelBuiltinTool>,
    /// Provider-enforced shared ceiling for provider-hosted built-in calls.
    ///
    /// This must be present exactly when `builtin_tools` is nonempty so the
    /// matching budget reservation can conservatively cover provider-hosted
    /// units without authorizing an unrelated wire ceiling.
    pub maximum_builtin_tool_calls: Option<u64>,
    /// Host-selected visible reasoning-summary behavior.
    #[serde(default)]
    pub reasoning_summary: ModelReasoningSummaryRequest,
    /// Host-selected reasoning effort. `Unspecified` preserves the active
    /// provider/model profile default and is distinct from explicit `None`.
    #[serde(default)]
    pub reasoning_effort: ModelReasoningEffort,
    /// Optional structured-output schema.
    pub output_schema: Option<serde_json::Value>,
    /// Maximum requested output tokens.
    pub maximum_output_tokens: Option<u64>,
}

pub(crate) fn native_approved_outcome_hash(value: &serde_json::Value) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Outcome {
        format_version: u32,
        kind: String,
        tool_call_id: Uuid,
        provider_call_id: String,
        tool_id: String,
        state: String,
        output: serde_json::Value,
    }
    let outcome: Outcome = serde_json::from_value(value.clone()).ok()?;
    if outcome.format_version != 1
        || outcome.kind != "FrameworkApprovedToolOutcome"
        || outcome.tool_call_id.is_nil()
        || !valid_provider_reference(&outcome.provider_call_id)
        || outcome.tool_id.trim().is_empty()
        || outcome.tool_id.len() > 200
        || !matches!(outcome.state.as_str(), "completed" | "execution_failed")
        || serde_json::to_vec(&outcome.output).map_or(true, |bytes| bytes.len() > 2 * 1024 * 1024)
    {
        return None;
    }
    Some(hex::encode(sha2::Sha256::digest(
        serde_json::to_vec(value).ok()?,
    )))
}

impl ModelRequest {
    pub(crate) fn native_approved_outcome_hash(&self) -> Option<String> {
        if !matches!(
            (&self.continuation_mode, &self.continuation),
            (
                ModelContinuationMode::ProviderRetained,
                Some(ModelContinuation::ProviderResponse { .. })
            )
        ) {
            return None;
        }
        let Some(ModelInputBlock::Json { value }) = self.input.first() else {
            return None;
        };
        if self.input[1..]
            .iter()
            .any(|block| !matches!(block, ModelInputBlock::Text { .. }))
        {
            return None;
        }
        native_approved_outcome_hash(value)
    }

    /// Validates bounded, provider-neutral request invariants.
    ///
    /// Provider adapters still apply their own capability and protocol limits.
    pub fn validate(&self) -> Result<(), ProviderError> {
        self.reasoning_summary.validate()?;
        if self.model.trim().is_empty() || self.model.len() > 200 {
            return Err(ProviderError::InvalidRequest);
        }
        if self.instructions.len() > 32
            || self
                .instructions
                .iter()
                .any(|instruction| instruction.len() > 1024 * 1024)
            || self.input.len() > 256
            || self.tools.len() > 128
            || self.builtin_tools.len() > 16
            || self
                .maximum_builtin_tool_calls
                .is_some_and(|calls| calls == 0 || calls > 64)
            || self
                .maximum_output_tokens
                .is_some_and(|tokens| tokens == 0 || tokens > u64::from(u32::MAX))
            || self.output_schema.as_ref().is_some_and(|schema| {
                !schema.is_object()
                    || serde_json::to_vec(schema)
                        .map_or(true, |encoded| encoded.len() > 1024 * 1024)
            })
        {
            return Err(ProviderError::InvalidRequest);
        }
        match (&self.continuation_mode, &self.continuation) {
            (
                ModelContinuationMode::ProviderRetained,
                Some(ModelContinuation::ProviderResponse { response_id }),
            ) if valid_provider_reference(response_id) => {}
            (ModelContinuationMode::ProviderRetained, None)
            | (ModelContinuationMode::StatelessReplay, None) => {}
            (
                ModelContinuationMode::StatelessReplay,
                Some(ModelContinuation::StatelessConversation {
                    instructions,
                    messages,
                }),
            ) if self.instructions.is_empty()
                && valid_instructions(instructions)
                && validate_stateless_messages(messages, &self.input, &self.tools) => {}
            _ => return Err(ProviderError::InvalidRequest),
        }
        let has_tool_results = self
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }));
        if has_tool_results != self.continuation.is_some()
            && self.native_approved_outcome_hash().is_none()
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut tool_result_call_ids = BTreeSet::new();
        let mut attachment_ids = BTreeSet::new();
        for block in &self.input {
            if matches!(block, ModelInputBlock::Text { text } if text.len() > 16 * 1024 * 1024)
                || matches!(block, ModelInputBlock::Json { value }
                    if serde_json::to_vec(value)
                        .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024))
            {
                return Err(ProviderError::InvalidRequest);
            }
            if let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = block
                && (!valid_provider_reference(call_id)
                    || tool_id.is_empty()
                    || tool_id.len() > 200
                    || !tool_result_call_ids.insert(call_id.as_str())
                    || serde_json::to_vec(output)
                        .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024))
            {
                return Err(ProviderError::InvalidRequest);
            }
            if let ModelInputBlock::Attachment {
                attachment_id,
                mime,
                byte_count,
                sha256,
            } = block
                && (Uuid::parse_str(attachment_id).is_err()
                    || !crate::valid_mime(mime)
                    || *byte_count == 0
                    || *byte_count > 100 * 1024 * 1024
                    || !crate::valid_sha256(sha256)
                    || !attachment_ids.insert(attachment_id.as_str()))
            {
                return Err(ProviderError::InvalidRequest);
            }
        }
        let mut provider_names = BTreeSet::new();
        let mut tool_ids = BTreeSet::new();
        for tool in &self.tools {
            tool.validate()?;
            if !provider_names.insert(tool.provider_name.as_str())
                || !tool_ids.insert(tool.tool_id.as_str())
            {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if self.continuation_mode == ModelContinuationMode::StatelessReplay
            && !self.tools.is_empty()
            && (self
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
                || !self.builtin_tools.is_empty()
                || self.output_schema.is_some())
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut builtin_kinds = BTreeSet::new();
        for builtin in &self.builtin_tools {
            let valid = match builtin {
                ModelBuiltinTool::WebSearch { domains } => {
                    builtin_kinds.insert("web_search") && domains.validate()
                }
                // A caller-authored provider store ID is not durable creation,
                // ownership, scope, retention, cost, or deletion authority.
                // Keep this legacy wire shape closed until it can be replaced
                // by a crate-authored logical reference resolved from the
                // complete provider-file lifecycle.
                ModelBuiltinTool::FileSearch { .. } => false,
                ModelBuiltinTool::CodeInterpreter => builtin_kinds.insert("code_interpreter"),
                ModelBuiltinTool::ImageGeneration => builtin_kinds.insert("image_generation"),
            };
            if !valid {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if self.builtin_tools.is_empty() != self.maximum_builtin_tool_calls.is_none() {
            return Err(ProviderError::InvalidRequest);
        }
        if self.serialized_metadata_bytes().is_none() {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(())
    }

    pub(crate) fn maximum_builtin_tool_calls(&self) -> u64 {
        if self.builtin_tools.is_empty() {
            0
        } else {
            self.maximum_builtin_tool_calls.unwrap_or(0)
        }
    }

    /// Returns the conservative byte ceiling an inference egress manifest must
    /// cover for this complete provider-neutral request.
    ///
    /// The value includes fixed serialization overhead, every instruction and
    /// input block, tool and built-in definitions, continuation/output schema,
    /// Base64 expansion of declared attachment bytes, and, for every
    /// entity-reference handle in the input or replayed history, the bytes
    /// that handle reserves for its data plus
    /// [`crate::AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES`]. It is an egress
    /// capacity bound, not an exact provider wire-size or authorization proof.
    pub fn conservative_egress_bytes(&self) -> u64 {
        let serialized_bytes = self.serialized_metadata_bytes().unwrap_or(u64::MAX);
        let encoded_attachment_bytes = self
            .input
            .iter()
            .filter_map(|block| match block {
                ModelInputBlock::Attachment { byte_count, .. } => Some(
                    byte_count
                        .saturating_add(2)
                        .checked_div(3)
                        .unwrap_or(u64::MAX)
                        .saturating_mul(4),
                ),
                ModelInputBlock::Text { .. }
                | ModelInputBlock::Json { .. }
                | ModelInputBlock::ToolResult { .. } => None,
            })
            .fold(0_u64, u64::saturating_add);
        serialized_bytes.saturating_add(encoded_attachment_bytes)
    }

    /// Returns the final provider-specific conservative request bytes after
    /// applying every crate-owned schema projection.
    ///
    /// This is the value an inference manifest must authorize. In particular,
    /// native OpenAI strict schemas are sized after optional-value envelopes
    /// are installed, so a continuation cannot add unmanifested content at
    /// the adapter boundary.
    ///
    /// # Errors
    ///
    /// Returns a local provider error when a required projection is invalid or
    /// non-reversible.
    pub fn conservative_provider_egress_bytes(
        &self,
        provider_kind: &ProviderKind,
    ) -> Result<u64, ProviderError> {
        Ok(self
            .provider_projection(provider_kind)?
            .conservative_egress_bytes())
    }

    /// Deterministic conservative token ceiling for the exact final request.
    ///
    /// One token per serialized byte is deliberately conservative for byte
    /// tokenizers while remaining content-free and provider independent.
    ///
    /// The figure counts every tool and built-in definition on every turn,
    /// including retained-session turns whose tool surface was frozen when
    /// the session was registered. It is an egress disclosure ceiling, not a
    /// usage forecast: a large generated tool catalogue can dominate it while
    /// actual per-turn input usage is far lower. Provider-call construction
    /// seals this whole figure into the model-inference manifest. A prepared
    /// task-context continuation whose budget input-token estimate is below it
    /// is admitted only when the estimate covers the per-turn share (this
    /// figure minus [`Self::conservative_provider_tool_surface_tokens`]) of a
    /// provider-retained continuation, and then executes, including through a
    /// static-offering reset, only via a provider session whose adapter
    /// freezes its tool surface at registration; see
    /// `AiProviderCallPlan::admitted_on_frozen_tool_surface_share`. Every
    /// other plan still requires the whole figure.
    ///
    /// # Errors
    ///
    /// Returns an error under the same conditions as
    /// [`Self::conservative_provider_egress_bytes`].
    pub fn conservative_provider_egress_tokens(
        &self,
        provider_kind: &ProviderKind,
    ) -> Result<u64, ProviderError> {
        self.conservative_provider_egress_bytes(provider_kind)
    }

    /// Share of [`Self::conservative_provider_egress_tokens`] attributable to
    /// tool and built-in tool definitions after provider projection.
    ///
    /// The value uses the same one-token-per-byte rule and per-item overhead,
    /// so it never exceeds the full ceiling; the difference is the per-turn
    /// instructions, input, continuation, output schema, and fixed overhead.
    /// It does not change what the egress manifest must authorize and proves
    /// nothing about whether a provider re-sends a frozen tool surface on the
    /// wire; that proof comes only from the registered adapter's
    /// [`AiProvider::freezes_session_tool_surface`].
    ///
    /// [`AiProvider::freezes_session_tool_surface`]: super::AiProvider::freezes_session_tool_surface
    ///
    /// # Errors
    ///
    /// Returns an error under the same conditions as
    /// [`Self::conservative_provider_egress_bytes`].
    pub fn conservative_provider_tool_surface_tokens(
        &self,
        provider_kind: &ProviderKind,
    ) -> Result<u64, ProviderError> {
        Ok(self
            .provider_projection(provider_kind)?
            .tool_surface_bytes()
            .unwrap_or(u64::MAX))
    }

    fn provider_projection(
        &self,
        provider_kind: &ProviderKind,
    ) -> Result<std::borrow::Cow<'_, Self>, ProviderError> {
        if provider_kind != &ProviderKind::OpenAi {
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        let mut projected = self.clone();
        for tool in &mut projected.tools {
            if tool.strict {
                tool.parameters = crate::OpenAiStrictToolProjection::compile(&tool.parameters)?
                    .provider_schema()
                    .clone();
            }
        }
        Ok(std::borrow::Cow::Owned(projected))
    }

    fn tool_surface_bytes(&self) -> Option<u64> {
        let mut total = 64_u64
            .saturating_mul(self.tools.len() as u64)
            .checked_add(64_u64.saturating_mul(self.builtin_tools.len() as u64))?;
        for tool in &self.tools {
            total = total.checked_add(serialized_bytes(tool)?)?;
        }
        for builtin in &self.builtin_tools {
            total = total.checked_add(serialized_bytes(builtin)?)?;
        }
        Some(total)
    }

    fn serialized_metadata_bytes(&self) -> Option<u64> {
        let mut total = 4_096_u64
            .checked_add(serialized_bytes(&self.model)?)?
            .checked_add(64_u64.saturating_mul(self.instructions.len() as u64))?
            .checked_add(64_u64.saturating_mul(self.input.len() as u64))?
            .checked_add(64_u64.saturating_mul(self.tools.len() as u64))?
            .checked_add(64_u64.saturating_mul(self.builtin_tools.len() as u64))?
            .checked_add(serialized_bytes(&self.reasoning_summary)?)?
            .checked_add(serialized_bytes(&self.reasoning_effort)?)?;
        for instruction in &self.instructions {
            total = total.checked_add(serialized_bytes(instruction)?)?;
        }
        for block in &self.input {
            total = total.checked_add(serialized_bytes(block)?)?;
        }
        for tool in &self.tools {
            total = total.checked_add(serialized_bytes(tool)?)?;
        }
        for builtin in &self.builtin_tools {
            total = total.checked_add(serialized_bytes(builtin)?)?;
        }
        if let Some(continuation) = &self.continuation {
            total = total.checked_add(serialized_bytes(continuation)?)?;
        }
        if let Some(schema) = &self.output_schema {
            total = total.checked_add(serialized_bytes(schema)?)?;
        }
        // A request holds entity-reference handles only. What they resolve to
        // is added at dispatch, so reserve its bytes here: every manifest and
        // budget estimate sealed over this request already covers it.
        total = total.checked_add(crate::entity_references::reserved_egress_bytes(
            self.continuation.as_ref(),
            &self.input,
        ))?;
        (total <= MAXIMUM_PROVIDER_REQUEST_METADATA_BYTES).then_some(total)
    }
}

fn valid_instructions(instructions: &[String]) -> bool {
    instructions.len() <= 32
        && instructions
            .iter()
            .all(|instruction| instruction.len() <= 1024 * 1024)
}

fn validate_stateless_messages(
    messages: &[ModelConversationMessage],
    input: &[ModelInputBlock],
    tools: &[ModelToolDefinition],
) -> bool {
    if messages.len() < 2 || messages.len() > 256 || tools.is_empty() {
        return false;
    }
    let definitions = tools
        .iter()
        .map(|tool| {
            (
                tool.tool_id.as_str(),
                (tool.provider_name.as_str(), tool.fingerprint.as_str()),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut call_ids = BTreeSet::new();
    let mut pending: Vec<&ModelConversationToolCall> = Vec::new();
    let mut tool_result_count = 0_usize;
    let mut expecting_assistant = false;
    for (index, message) in messages.iter().enumerate() {
        match message {
            ModelConversationMessage::User { content }
                if index == 0
                    && !content.is_empty()
                    && content.len() <= 256
                    && content.iter().all(valid_stateless_user_block) =>
            {
                expecting_assistant = true;
            }
            ModelConversationMessage::Assistant {
                content,
                tool_calls,
            } if expecting_assistant
                && content.len() <= 16 * 1024 * 1024
                && !tool_calls.is_empty()
                && tool_calls.len() <= 64
                && tool_calls.iter().all(|call| {
                    definitions.get(call.tool_id.as_str()).is_some_and(
                        |(provider_name, fingerprint)| {
                            *provider_name == call.provider_name
                                && *fingerprint == call.tool_fingerprint
                                && valid_provider_reference(&call.call_id)
                                && call_ids.insert(call.call_id.as_str())
                                && call.arguments.is_object()
                                && serde_json::to_vec(&call.arguments)
                                    .is_ok_and(|encoded| encoded.len() <= 16 * 1024 * 1024)
                        },
                    )
                }) =>
            {
                pending = tool_calls.iter().collect();
                expecting_assistant = false;
            }
            ModelConversationMessage::Tool {
                call_id,
                tool_id,
                provider_name,
                output,
            } if !expecting_assistant && !pending.is_empty() => {
                let expected = pending.remove(0);
                if call_id != &expected.call_id
                    || tool_id != &expected.tool_id
                    || provider_name != &expected.provider_name
                    || serde_json::to_vec(output)
                        .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024)
                {
                    return false;
                }
                tool_result_count = match tool_result_count.checked_add(1) {
                    Some(count) if count <= MAXIMUM_STATELESS_TOOL_RESULTS => count,
                    _ => return false,
                };
                if pending.is_empty() {
                    expecting_assistant = true;
                }
            }
            _ => return false,
        }
    }
    if expecting_assistant || pending.is_empty() || input.len() != pending.len() {
        return false;
    }
    input.iter().zip(pending).all(|(block, expected)| {
        matches!(block, ModelInputBlock::ToolResult { call_id, tool_id, .. }
            if call_id == &expected.call_id && tool_id == &expected.tool_id)
    }) && tool_result_count.saturating_add(input.len()) <= MAXIMUM_STATELESS_TOOL_RESULTS
}

fn valid_stateless_user_block(block: &ModelInputBlock) -> bool {
    match block {
        ModelInputBlock::Text { text } => text.len() <= 16 * 1024 * 1024,
        ModelInputBlock::Json { value } => {
            serde_json::to_vec(value).is_ok_and(|encoded| encoded.len() <= 16 * 1024 * 1024)
        }
        ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => false,
    }
}

pub(super) fn tool_result_egress_bytes(request: &ModelRequest) -> Vec<u64> {
    let historical = request
        .continuation
        .as_ref()
        .into_iter()
        .flat_map(|continuation| match continuation {
            ModelContinuation::StatelessConversation { messages, .. } => messages.as_slice(),
            ModelContinuation::ProviderResponse { .. } => &[],
        })
        .filter_map(|message| match message {
            ModelConversationMessage::Tool {
                call_id,
                tool_id,
                output,
                ..
            } => Some((call_id, tool_id, output)),
            ModelConversationMessage::User { .. } | ModelConversationMessage::Assistant { .. } => {
                None
            }
        });
    historical
        .chain(request.input.iter().filter_map(|block| match block {
            ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } => Some((call_id, tool_id, output)),
            ModelInputBlock::Text { .. }
            | ModelInputBlock::Attachment { .. }
            | ModelInputBlock::Json { .. } => None,
        }))
        .map(|(call_id, tool_id, output)| {
            u64::try_from(
                call_id
                    .len()
                    .saturating_add(tool_id.len())
                    .saturating_add(output.to_string().len()),
            )
            .unwrap_or(u64::MAX)
        })
        .collect()
}

fn serialized_bytes(value: &impl Serialize) -> Option<u64> {
    serde_json::to_vec(value)
        .ok()
        .and_then(|encoded| u64::try_from(encoded.len()).ok())
}

pub(crate) fn valid_web_domain(value: &str) -> bool {
    let value = value.strip_prefix("*.").unwrap_or(value);
    !value.is_empty()
        && value.len() <= 253
        && !value.starts_with(['.', '-'])
        && !value.ends_with(['.', '-'])
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub(super) fn valid_provider_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}
