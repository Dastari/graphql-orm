use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;

use super::super::service::OrmAiApprovalService;
use super::super::types::HIGH_IMPACT_RISK;
use crate::orm_support::map_orm;
use crate::persistence::AiToolCallRecord;
use crate::{
    AiApprovalBinding, AiError, AiRunLease, AiToolId, AiToolOperationDomain, AiToolOperationKind,
    AiToolRisk, ToolMaturity,
};

impl OrmAiApprovalService {
    pub(in crate::orm_approvals) async fn require_registered_binding(
        &self,
        lease: &AiRunLease,
        binding: &AiApprovalBinding,
        expected_state: &str,
    ) -> Result<bool, AiError> {
        let call = AiToolCallRecord::find_by_id(&self.database, &binding.tool_call_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let tool_id = AiToolId::parse(call.tool_id.clone())?;
        let mut high_impact = call.risk == HIGH_IMPACT_RISK;
        if call.run_id != lease.run_id().0
            || call.lease_generation != lease.lease_generation()
            || call.state != expected_state
            || call.argument_hash != binding.argument_hash
            || call.tool_fingerprint != binding.tool_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        if let Some(descriptor) = self.tool_catalog.descriptor(&tool_id) {
            if descriptor.fingerprint != binding.tool_fingerprint
                || descriptor.graphql_contract.as_ref() != Some(&binding.operation)
                || descriptor.operation_kind != AiToolOperationKind::Mutation
                || descriptor.operation_domain != AiToolOperationDomain::Application
                || ((descriptor.maturity != ToolMaturity::SupervisedWrite
                    || descriptor.approval != crate::AiApprovalRule::OneShot)
                    && !crate::runtime::is_automatic_application_mutation(descriptor))
                || matches!(
                    descriptor.risk,
                    AiToolRisk::ReadOnly | AiToolRisk::Proposal | AiToolRisk::Secret
                )
            {
                return Err(AiError::Forbidden);
            }
            // The registered descriptor is authoritative even if the stored
            // call row recorded a lower risk.
            high_impact |= descriptor.risk == AiToolRisk::HighImpact;
            return Ok(high_impact);
        }
        let capability = self
            .tool_catalog
            .mutation_capability(&tool_id)
            .ok_or(AiError::Forbidden)?;
        let semantic = binding
            .operation
            .semantic_operation()
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != binding.tool_fingerprint
            || capability.execution_policy() != AiMutationExecutionPolicy::ApprovalRequired
            || capability.target_id() != &binding.operation.target_id
            || capability.finished_schema_fingerprint() != binding.operation.schema_fingerprint
            || capability.semantic_catalog_fingerprint() != semantic.catalog_fingerprint()
            || capability.semantic_operation_fingerprint() != semantic.operation_fingerprint()
            || capability.field_name() != semantic.field_name()
            || semantic.kind().graphql_orm_kind()
                != graphql_orm::graphql::orm::GraphqlOperationKind::Mutation
        {
            return Err(AiError::Forbidden);
        }
        Ok(high_impact)
    }
}
