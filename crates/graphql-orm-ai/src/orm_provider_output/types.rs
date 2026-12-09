//! Public limits and persisted-output types for fenced provider turns.

use time::Duration;
use uuid::Uuid;

use crate::{AiError, AiRunLease};

/// Deployment hard limits for completed assistant-message persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiProviderOutputLimits {
    pub(super) maximum_block_bytes: usize,
    pub(super) maximum_blocks: usize,
    pub(super) maximum_preview_bytes: usize,
    pub(super) maximum_total_bytes: usize,
    pub(super) maximum_principal_age: Duration,
}

impl AiProviderOutputLimits {
    /// Creates validated transcript persistence limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless block/preview/total
    /// bounds are positive, block count is within `1..=4096`, total capacity is
    /// at least one block and at most 64 MiB, and principal freshness is
    /// positive.
    pub fn new(
        maximum_block_bytes: usize,
        maximum_blocks: usize,
        maximum_preview_bytes: usize,
        maximum_total_bytes: usize,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if maximum_block_bytes == 0
            || !(1..=4_096).contains(&maximum_blocks)
            || maximum_preview_bytes == 0
            || maximum_preview_bytes > maximum_block_bytes
            || maximum_total_bytes < maximum_block_bytes
            || maximum_total_bytes > 64 * 1024 * 1024
            || !maximum_principal_age.is_positive()
        {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-output limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_block_bytes,
            maximum_blocks,
            maximum_preview_bytes,
            maximum_total_bytes,
            maximum_principal_age,
        })
    }
}

impl Default for AiProviderOutputLimits {
    fn default() -> Self {
        Self {
            maximum_block_bytes: 1024 * 1024,
            maximum_blocks: 64,
            maximum_preview_bytes: 4 * 1024,
            maximum_total_bytes: 64 * 1024 * 1024,
            maximum_principal_age: Duration::minutes(5),
        }
    }
}

/// Durable result of a fenced assistant-message append.
#[derive(Clone, Debug)]
pub struct AiPersistedProviderOutput {
    pub(super) message_id: Uuid,
    pub(super) block_count: usize,
    pub(super) lease: AiRunLease,
}

impl AiPersistedProviderOutput {
    /// Assistant message identifier.
    pub const fn message_id(&self) -> Uuid {
        self.message_id
    }

    /// Number of separately windowable content blocks.
    pub const fn block_count(&self) -> usize {
        self.block_count
    }

    /// Renewed lease proof required for the next fenced write or completion.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result and returns its renewed lease proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }

    #[cfg(test)]
    pub(crate) fn test_output(lease: AiRunLease) -> Self {
        Self {
            message_id: Uuid::new_v4(),
            block_count: 1,
            lease,
        }
    }
}
