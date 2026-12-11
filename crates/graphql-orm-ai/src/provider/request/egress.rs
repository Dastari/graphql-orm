use serde::Serialize;

use crate::provider::{ProviderError, ProviderKind};

use super::types::{ModelContinuation, ModelConversationMessage, ModelInputBlock, ModelRequest};

const MAXIMUM_PROVIDER_REQUEST_METADATA_BYTES: u64 = 64 * 1024 * 1024;

impl ModelRequest {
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
    /// [`AiProvider::freezes_session_tool_surface`]: crate::provider::AiProvider::freezes_session_tool_surface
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

    pub(super) fn serialized_metadata_bytes(&self) -> Option<u64> {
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

pub(in crate::provider) fn tool_result_values(
    request: &ModelRequest,
) -> impl Iterator<Item = (bool, &str, &str, &serde_json::Value)> {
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
            } => Some((true, call_id.as_str(), tool_id.as_str(), output)),
            ModelConversationMessage::User { .. } | ModelConversationMessage::Assistant { .. } => {
                None
            }
        });
    historical.chain(request.input.iter().filter_map(|block| match block {
        ModelInputBlock::ToolResult {
            call_id,
            tool_id,
            output,
        } => Some((false, call_id.as_str(), tool_id.as_str(), output)),
        ModelInputBlock::Text { .. }
        | ModelInputBlock::Attachment { .. }
        | ModelInputBlock::Json { .. } => None,
    }))
}

pub(crate) fn tool_result_egress_bytes(
    call_id: &str,
    tool_id: &str,
    output: &serde_json::Value,
) -> u64 {
    u64::try_from(
        call_id
            .len()
            .saturating_add(tool_id.len())
            .saturating_add(output.to_string().len()),
    )
    .unwrap_or(u64::MAX)
}

fn serialized_bytes(value: &impl Serialize) -> Option<u64> {
    serde_json::to_vec(value)
        .ok()
        .and_then(|encoded| u64::try_from(encoded.len()).ok())
}
