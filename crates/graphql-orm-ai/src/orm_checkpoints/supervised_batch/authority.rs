//! Hierarchical rule and current-authority reauthorization checks for
//! supervised tool-batch checkpoint adoption.

use agql_auth::ResolvedPrincipal;

use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::{AiContentProtectionPolicy, AiError, AiRuleRunUsage, AiRunLease, AiScope};

pub(super) struct SupervisedBatchAuthorityExpectation<'a> {
    pub(super) scope: &'a AiScope,
    pub(super) principal: &'a ResolvedPrincipal,
    pub(super) policy: &'a AiContentProtectionPolicy,
    pub(super) rule_fingerprint: &'a str,
    pub(super) rule_usage: &'a AiRuleRunUsage,
    pub(super) tool_fingerprint: &'a str,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_supervised_batch_authority(
        &self,
        lease: &AiRunLease,
        expected: SupervisedBatchAuthorityExpectation<'_>,
    ) -> Result<(), AiError> {
        let rules = self
            .rule_resolver
            .resolve_rules(lease, expected.scope)
            .await?;
        if rules.rules().fingerprint() != expected.rule_fingerprint
            || expected.rule_usage.validate(&rules).is_err()
            || rules.rules().constrain_tool(
                expected.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let (current, current_policy) = self.current_policy(lease, expected.scope).await?;
        let final_rules = self
            .rule_resolver
            .resolve_rules(lease, expected.scope)
            .await?;
        if current_policy != *expected.policy
            || expected.principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != expected.rule_fingerprint
            || expected.rule_usage.validate(&final_rules).is_err()
            || final_rules.rules().constrain_tool(
                expected.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }
}
