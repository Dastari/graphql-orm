//! `AiContentProtectionPolicyResolver` implementation for `OrmAiConfigurationService`.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use super::super::service::OrmAiConfigurationService;
use super::support::{load_content_policy, parse_protection_mode};
use crate::{
    AiConfigurationAction, AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiError,
    AiScope,
};

#[async_trait]
impl AiContentProtectionPolicyResolver for OrmAiConfigurationService {
    async fn resolve(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        self.require_access(
            principal,
            scope,
            AiConfigurationAction::ReadContentProtection,
        )
        .await?;
        let record = load_content_policy(&self.database, scope)
            .await?
            .ok_or(AiError::RuntimeNotReady)?;
        let mode = parse_protection_mode(&record.protection_mode)?;
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode,
            key_policy_reference: record.key_policy_reference,
            version: u64::try_from(record.row_version).map_err(|_| AiError::PersistenceFailed)?,
            ready: record.ready && record.migration_state == "ready",
        })
    }
}
