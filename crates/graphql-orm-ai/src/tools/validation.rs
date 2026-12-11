use graphql_orm::graphql::orm::AiMutationExecutionPolicy;

use super::authorization::AiToolPolicySet;
use super::catalog::AiToolCatalog;
use super::target_policy::AiGeneratedGraphqlTargetPolicySet;
use crate::{
    AiApprovalRule, AiDisclosureSchema, AiError, AiToolDescriptor, AiToolId, AiToolOperationDomain,
    AiToolOperationKind, AiToolRisk, ModelToolDefinition, ToolGraphqlRequest, ToolMaturity,
};

impl AiToolCatalog {
    pub(crate) fn validate_typed_target_bindings(
        &self,
        targets: &crate::GraphqlExecutionTargetRegistry,
    ) -> Result<(), AiError> {
        let bindings = self
            .query_capabilities()
            .map(|capability| {
                (
                    capability.id(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            })
            .chain(self.mutation_capabilities().map(|capability| {
                (
                    capability.id(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            }))
            .chain(self.subscription_capabilities().map(|capability| {
                (
                    capability.id(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            }));
        for (id, target, fingerprint) in bindings {
            if !targets.matches_schema(target, fingerprint) {
                return Err(AiError::InvalidConfiguration(format!(
                    "GraphQL capability {} schema binding does not match its active target",
                    id.as_str()
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_offered_tool_binding(
        &self,
        definition: &ModelToolDefinition,
        targets: &crate::GraphqlExecutionTargetRegistry,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let (fingerprint, target, schema, description, parameters) =
            if let Some(descriptor) = self.descriptor(&id) {
                let contract = descriptor
                    .graphql_contract
                    .as_ref()
                    .ok_or(AiError::Forbidden)?;
                (
                    descriptor.fingerprint.as_str(),
                    &contract.target_id,
                    contract.schema_fingerprint.as_str(),
                    descriptor.description.as_str(),
                    &descriptor.argument_schema,
                )
            } else if let Some(capability) = self.query_capabilities.get(&id) {
                (
                    capability.fingerprint(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                    capability.description(),
                    capability.compact_argument_schema(),
                )
            } else if let Some(capability) = self.mutation_capability(&id) {
                (
                    capability.fingerprint(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                    capability.description(),
                    capability.compact_argument_schema(),
                )
            } else if let Some(capability) = self.subscription_capability(&id) {
                (
                    capability.fingerprint(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                    capability.description(),
                    capability.compact_argument_schema(),
                )
            } else {
                return if crate::AiCapabilityBrokerOperation::from_tool_id(&id).is_some()
                    && crate::capability_delivery::is_broker_surface_definition(definition)
                {
                    Ok(())
                } else {
                    Err(AiError::Forbidden)
                };
            };
        if definition.fingerprint != fingerprint
            || definition.description != description
            || definition.parameters != *parameters
            || !targets.matches_schema(target, schema)
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(crate) fn validate_execution_request(
        &self,
        id: &AiToolId,
        request: &ToolGraphqlRequest,
        maximum_maturity: ToolMaturity,
    ) -> Result<(&AiToolDescriptor, &AiDisclosureSchema), AiError> {
        let registered = self.tools.get(id).ok_or(AiError::Forbidden)?;
        let descriptor = &registered.descriptor;
        let disclosure = registered
            .disclosure_schema
            .as_ref()
            .ok_or(AiError::Forbidden)?;
        if descriptor.maturity > maximum_maturity
            || descriptor.operation_kind == AiToolOperationKind::Internal
            || descriptor.document != request.document
            || descriptor.graphql_contract.as_ref() != Some(&request.contract)
            || request.operation_name != request.contract.operation_name
            || descriptor.result_projection != request.contract.result_projection_fingerprint
            || disclosure.validate().is_err()
            || disclosure.fingerprint() != request.contract.disclosure_schema_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        if !registered.argument_validator.is_valid(&request.variables) {
            return Err(AiError::InvalidInput(
                "tool arguments do not match the registered schema".to_owned(),
            ));
        }
        Ok((descriptor, disclosure))
    }

    pub(crate) fn validate_read_only_model_definition(
        &self,
        definition: &ModelToolDefinition,
        policy: &AiToolPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let descriptor = self.descriptor(&id).ok_or(AiError::Forbidden)?;
        if !policy.allows(descriptor)
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.risk != AiToolRisk::ReadOnly
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
            || definition.fingerprint != descriptor.fingerprint
            || definition.description != descriptor.description
            || definition.parameters != descriptor.argument_schema
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(crate) fn validate_generated_query_model_definition(
        &self,
        definition: &ModelToolDefinition,
        targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let capability = self.query_capabilities.get(&id).ok_or(AiError::Forbidden)?;
        if !targets.allows_query_capability(capability)
            || definition.fingerprint != capability.fingerprint()
            || definition.description != capability.description()
            || definition.parameters != *capability.compact_argument_schema()
            || !definition.strict
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(crate) fn validate_classified_model_definition(
        &self,
        definition: &ModelToolDefinition,
        static_policy: &AiToolPolicySet,
        generated_targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<(ToolMaturity, AiApprovalRule), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let registered_kinds = usize::from(self.tools.contains_key(&id))
            + usize::from(self.query_capabilities.contains_key(&id))
            + usize::from(self.mutation_capabilities.contains_key(&id))
            + usize::from(self.subscription_capabilities.contains_key(&id));
        if registered_kinds != 1 {
            return Err(AiError::Forbidden);
        }
        if let Some(descriptor) = self.descriptor(&id) {
            if crate::runtime::is_automatic_application_mutation(descriptor) {
                if !static_policy.allows(descriptor)
                    || definition.fingerprint != descriptor.fingerprint
                    || definition.description != descriptor.description
                    || definition.parameters != descriptor.argument_schema
                    || !definition.strict
                {
                    return Err(AiError::Forbidden);
                }
            } else {
                self.validate_supervised_model_definition(definition, static_policy)?;
            }
            return Ok((descriptor.maturity, descriptor.approval));
        }
        if self.query_capabilities.contains_key(&id) {
            self.validate_generated_query_model_definition(definition, generated_targets)?;
            return Ok((ToolMaturity::ReadOnly, AiApprovalRule::None));
        }
        match self.validate_generated_mutation_model_definition(definition, generated_targets)? {
            AiMutationExecutionPolicy::Automatic => {
                Ok((ToolMaturity::AutonomousWrite, AiApprovalRule::None))
            }
            AiMutationExecutionPolicy::ApprovalRequired => {
                Ok((ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot))
            }
            AiMutationExecutionPolicy::Prohibited => Err(AiError::Forbidden),
        }
    }

    pub(crate) fn validate_read_capability_model_definition(
        &self,
        definition: &ModelToolDefinition,
        static_policy: &AiToolPolicySet,
        generated_targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let registered_kinds = usize::from(self.tools.contains_key(&id))
            + usize::from(self.query_capabilities.contains_key(&id))
            + usize::from(self.mutation_capabilities.contains_key(&id))
            + usize::from(self.subscription_capabilities.contains_key(&id));
        if registered_kinds != 1 {
            return Err(AiError::Forbidden);
        }
        if self.tools.contains_key(&id) {
            return self.validate_read_only_model_definition(definition, static_policy);
        }
        if self.query_capabilities.contains_key(&id) {
            return self.validate_generated_query_model_definition(definition, generated_targets);
        }
        Err(AiError::Forbidden)
    }

    pub(crate) fn validate_generated_mutation_model_definition(
        &self,
        definition: &ModelToolDefinition,
        targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<AiMutationExecutionPolicy, AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let capability = self
            .mutation_capabilities
            .get(&id)
            .ok_or(AiError::Forbidden)?;
        if !targets.allows_mutation_capability(capability)
            || definition.fingerprint != capability.fingerprint()
            || definition.description != capability.description()
            || definition.parameters != *capability.compact_argument_schema()
            || !definition.strict
        {
            return Err(AiError::Forbidden);
        }
        Ok(capability.execution_policy())
    }

    pub(crate) fn validate_supervised_model_definition(
        &self,
        definition: &ModelToolDefinition,
        policy: &AiToolPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let descriptor = self.descriptor(&id).ok_or(AiError::Forbidden)?;
        let safe_read = descriptor.operation_kind == AiToolOperationKind::Query
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::ReadOnly
            && descriptor.risk == AiToolRisk::ReadOnly
            && descriptor.approval == AiApprovalRule::None
            && descriptor.idempotent;
        let supervised_write = descriptor.operation_kind == AiToolOperationKind::Mutation
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::SupervisedWrite
            && matches!(
                descriptor.risk,
                AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
            )
            && descriptor.approval == AiApprovalRule::OneShot;
        if !policy.allows(descriptor)
            || !(safe_read || supervised_write)
            || definition.fingerprint != descriptor.fingerprint
            || definition.description != descriptor.description
            || definition.parameters != descriptor.argument_schema
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }
}
