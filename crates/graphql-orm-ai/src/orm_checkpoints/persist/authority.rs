//! Session binding and pre-/post-protection current-authority and rule
//! reauthorization checks for general checkpoint persistence.

use agql_auth::ResolvedPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;

use super::validation::PersistCheckpointRequest;
use crate::orm_checkpoints::payloads::CompletedToolCheckpointClass;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::validate_session_binding;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{AiAgentRuleResolution, AiContentProtectionPolicy, AiError, AiProviderCallResult};

pub(super) struct VerifiedPersistAuthority {
    pub(super) principal: ResolvedPrincipal,
    pub(super) policy: AiContentProtectionPolicy,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_persist_authority(
        &self,
        request: &PersistCheckpointRequest<'_>,
        completed_class: Option<CompletedToolCheckpointClass>,
    ) -> Result<VerifiedPersistAuthority, AiError> {
        let session = AiSessionRecord::find_by_id(
            self.run_service.custody_database(),
            &request.lease.session_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, request.lease, request.scope)?;
        let (principal, policy) = self.current_policy(request.lease, request.scope).await?;
        let current_rules = self
            .rule_resolver
            .resolve_rules(request.lease, request.scope)
            .await?;
        if current_rules.rules().fingerprint() != request.rules.fingerprint()
            || request.rule_usage.validate(&current_rules).is_err()
            || rules_reject_completed_class(&current_rules, request.result, completed_class)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(VerifiedPersistAuthority { principal, policy })
    }

    pub(super) async fn reverify_persist_authority(
        &self,
        request: &PersistCheckpointRequest<'_>,
        completed_class: Option<CompletedToolCheckpointClass>,
        authority: &VerifiedPersistAuthority,
    ) -> Result<(), AiError> {
        let (current, current_policy) = self.current_policy(request.lease, request.scope).await?;
        let final_rules = self
            .rule_resolver
            .resolve_rules(request.lease, request.scope)
            .await?;
        if current_policy != authority.policy
            || authority.principal.reference() != request.lease.principal_reference()
            || current.reference() != request.lease.principal_reference()
            || final_rules.rules().fingerprint() != request.rules.fingerprint()
            || request.rule_usage.validate(&final_rules).is_err()
            || rules_reject_completed_class(&final_rules, request.result, completed_class)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }
}

fn rules_reject_completed_class(
    resolved: &AiAgentRuleResolution,
    result: &AiProviderCallResult,
    completed_class: Option<CompletedToolCheckpointClass>,
) -> bool {
    completed_class.is_some_and(|class| {
        let (maturity, approval) = class.rule_binding();
        result.tool_calls().iter().any(|tool| {
            resolved
                .rules()
                .constrain_tool(tool.tool_fingerprint(), maturity, approval)
                != Some(approval)
        })
    })
}
