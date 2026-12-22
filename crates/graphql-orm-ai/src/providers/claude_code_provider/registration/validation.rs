use super::AiClaudeCodeRegistration;
use super::types::PROTOCOL;
use crate::{
    AiProviderSessionDescriptor, ModelContinuationMode, ModelInputBlock, ModelRequest,
    ProviderError, ProviderKind,
};

impl AiClaudeCodeRegistration {
    /// Whether a durable session belongs to this exact retained registration.
    pub(in crate::providers::claude_code_provider) fn matches(
        &self,
        descriptor: &AiProviderSessionDescriptor,
    ) -> bool {
        self.retained_sessions.is_some()
            && descriptor.provider_kind() == &ProviderKind::LocalHarness
            && descriptor.provider_profile_id() == self.profile_id
            && descriptor.provider_model() == self.model
            && descriptor.protocol_version() == PROTOCOL
            && descriptor.registration_fingerprint() == self.session_fingerprint()
    }

    pub(in crate::providers::claude_code_provider) fn validate_request(
        &self,
        request: &ModelRequest,
    ) -> Result<(), ProviderError> {
        request.validate()?;
        if request.model != self.model
            || request.reasoning_effort != self.effort
            || request.tools != self.tools
            || !request.instructions.is_empty()
            || request.continuation_mode != ModelContinuationMode::ProviderRetained
            // The only continuation is one approved outcome for a retained
            // session; tool results never come back through a new prompt.
            || (request.continuation.is_some()
                && (self.retained_sessions.is_none()
                    || request.native_approved_outcome_hash().is_none()))
            || !request.builtin_tools.is_empty()
            || request.output_schema.is_some()
            || request.maximum_builtin_tool_calls.is_some()
            || request.reasoning_summary != crate::ModelReasoningSummaryRequest::Disabled
            || request
                .maximum_output_tokens
                .is_none_or(|n| n == 0 || n > self.maximum_output_tokens)
            || request.input.is_empty()
            || request.input.iter().any(|block| {
                !matches!(
                    block,
                    ModelInputBlock::Text { .. } | ModelInputBlock::Json { .. }
                )
            })
            || request.conservative_egress_bytes() > self.maximum_input_bytes
        {
            return Err(ProviderError::Unsupported);
        }
        Ok(())
    }
}
