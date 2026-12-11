//! Host-owned model and option catalog service contract.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use crate::{AiError, AiScope};

use super::super::AiHarnessInstanceId;
use super::entry::AiHarnessModelCatalogEntry;

/// Host-owned model and option catalog service for AI harness instances.
#[async_trait]
pub trait AiHarnessModelCatalogService: Send + Sync {
    /// Lists the bounded model and option catalog for one `instance_id`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when access is denied,
    /// [`AiError::NotFound`] when the instance is unknown, or another
    /// [`AiError`] on failure.
    async fn list_models(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError>;
}
