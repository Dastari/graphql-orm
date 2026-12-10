//! Protected terminal assistant-output persistence boundary and default ORM adapter.

use async_trait::async_trait;

use crate::{
    AiError, AiPersistedProviderOutput, AiProviderCallResult, AiRunLease,
    OrmAiProviderOutputService,
};

/// Protected terminal assistant-output persistence boundary.
#[async_trait]
pub trait AiAgentProviderOutputWriter: Send + Sync {
    /// Persists one tool-free successful final provider result.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for stale binding/fence, current-access or
    /// protection denial, malformed output, or persistence failure.
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError>;
}

#[async_trait]
impl AiAgentProviderOutputWriter for OrmAiProviderOutputService {
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError> {
        self.persist(lease, result).await
    }
}
