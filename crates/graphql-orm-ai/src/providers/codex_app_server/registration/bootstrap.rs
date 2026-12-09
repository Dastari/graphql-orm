use sha2::{Digest, Sha256};

use super::super::constants::{
    MAXIMUM_BOOTSTRAP_INSTRUCTION_BLOCKS, MAXIMUM_BOOTSTRAP_INSTRUCTION_BYTES,
};
#[cfg(doc)]
use crate::ModelRequest;
use crate::ProviderError;

/// Static deployment-owned instructions installed when a retained Codex
/// thread is created.
///
/// This proof is deliberately separate from [`ModelRequest::instructions`].
/// A retained thread accepts no request-local instructions: browser input,
/// route context, secrets, resolver output, and model-authored text therefore
/// cannot be smuggled into the privileged developer-instruction channel. The
/// exact bounded text is fingerprinted into the immutable provider
/// registration and is rechecked at empty-thread creation, first activation,
/// and every resume.
#[derive(Clone, PartialEq, Eq)]
pub struct AiCodexAppServerBootstrapInstructions {
    pub(in crate::providers::codex_app_server) blocks: Vec<String>,
    pub(in crate::providers::codex_app_server) fingerprint: String,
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

    pub(in crate::providers::codex_app_server) fn from_blocks(
        blocks: Vec<String>,
    ) -> Result<Self, ProviderError> {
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

    pub(in crate::providers::codex_app_server) fn joined(&self) -> Option<String> {
        (!self.blocks.is_empty()).then(|| self.blocks.join("\n\n"))
    }
}

impl Default for AiCodexAppServerBootstrapInstructions {
    fn default() -> Self {
        Self::disabled()
    }
}
