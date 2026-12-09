use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::provider::{
    ModelBuiltinTool, ModelReasoningEffort, ModelReasoningSummaryRequest, ModelToolDefinition,
};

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

impl ModelRequest {
    pub(crate) fn maximum_builtin_tool_calls(&self) -> u64 {
        if self.builtin_tools.is_empty() {
            0
        } else {
            self.maximum_builtin_tool_calls.unwrap_or(0)
        }
    }
}
