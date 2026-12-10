use super::super::constants::{MAXIMUM_TEXT_BLOCKS, MAXIMUM_TEXT_BYTES, valid_identifier};
use super::super::registration::AiCodexAppServerBootstrapInstructions;
use super::types::AiCodexAppServerTurnInput;
use crate::{ModelWebSearchDomainPolicy, ProviderError};

impl AiCodexAppServerTurnInput {
    pub(in super::super) fn validate(&self) -> Result<(), ProviderError> {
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

    pub(in super::super) fn instruction_fingerprint(&self) -> Result<String, ProviderError> {
        Ok(
            AiCodexAppServerBootstrapInstructions::from_blocks(self.instructions.clone())?
                .fingerprint()
                .to_owned(),
        )
    }
}
