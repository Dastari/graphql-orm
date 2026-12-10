//! Current-principal rehydration, access, and content-protection checks for background retrieval.

use crate::{AiError, AiScope, AiSessionAction};

use super::super::types::AiOpenAiBackgroundReconciliationClaim;
use super::service::OrmAiOpenAiBackgroundRetrievalService;

impl OrmAiOpenAiBackgroundRetrievalService {
    pub(super) async fn require_current_authority(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
        scope: &AiScope,
    ) -> Result<(), AiError> {
        let now = self.clock.now();
        let principal = self
            .runtime
            .resolve_current_principal(&claim.principal_reference)
            .await?;
        if principal.resolved_at() > now
            || now - principal.resolved_at() > self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .runtime
            .access_policy()
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    claim.session_id,
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let protection = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), scope)
            .await?;
        if !protection.ready || protection.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(())
    }
}
