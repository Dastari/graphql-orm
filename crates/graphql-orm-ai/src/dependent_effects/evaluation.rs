use graphql_orm::graphql::orm::AiMutationExecutionPolicy;
use graphql_orm_operation_catalog::GeneratedGraphqlOperationCategory;

use crate::{AiError, AiToolId, GraphqlExecutionTargetId};

use super::policy::AiDependentEffectPolicy;
use super::types::{AiDependentEffectKind, AiDependentEffectRefusal};

/// The AI-relevant facts of one registered generated mutation.
///
/// `admitted` is whether the deployment's generated target policy currently
/// admits the mutation under its own execution policy.
#[derive(Clone, Copy, Debug)]
pub(super) struct AiMutationFacts<'a> {
    pub(super) target_id: &'a GraphqlExecutionTargetId,
    pub(super) entity: Option<&'a str>,
    pub(super) category: Option<GeneratedGraphqlOperationCategory>,
    pub(super) execution_policy: AiMutationExecutionPolicy,
    pub(super) admitted: bool,
}

impl AiDependentEffectPolicy {
    /// Decides one registered generated mutation against the facts of every
    /// registered generated mutation.
    ///
    /// # Errors
    ///
    /// Returns the first refusal for a delete root. A mutation that is not a
    /// generated delete is not this policy's concern and is always `Ok`.
    pub(super) fn permits<'a>(
        &self,
        root: AiMutationFacts<'a>,
        registered: impl Iterator<Item = AiMutationFacts<'a>> + Clone,
    ) -> Result<(), AiDependentEffectRefusal> {
        if !matches!(
            root.category,
            Some(
                GeneratedGraphqlOperationCategory::Delete
                    | GeneratedGraphqlOperationCategory::DeleteMany
            )
        ) {
            return Ok(());
        }
        let root_entity = root
            .entity
            .ok_or(AiDependentEffectRefusal::UnknownRootEntity)?;
        let effects = self
            .declared_effects(root.target_id, root_entity)
            .ok_or(AiDependentEffectRefusal::UndeclaredRoot)?;
        for effect in effects {
            if self
                .maximum_dependent_rows
                .is_some_and(|maximum| effect.maximum_rows.is_none_or(|rows| rows > maximum))
            {
                return Err(AiDependentEffectRefusal::RowBound {
                    entity: effect.entity.clone(),
                });
            }
            let required = match effect.effect {
                AiDependentEffectKind::Delete => GeneratedGraphqlOperationCategory::Delete,
                AiDependentEffectKind::SetNull { .. } => GeneratedGraphqlOperationCategory::Update,
            };
            // The dependent entity's own policy for the same kind of write,
            // never the root's.
            let allowed = registered.clone().any(|candidate| {
                candidate.target_id == root.target_id
                    && candidate.entity == Some(effect.entity.as_str())
                    && candidate.category == Some(required)
                    && candidate.admitted
                    && strictness(candidate.execution_policy) <= strictness(root.execution_policy)
            });
            if !allowed {
                return Err(AiDependentEffectRefusal::DependentPolicy {
                    entity: effect.entity.clone(),
                });
            }
        }
        Ok(())
    }
}

/// Applies an installed policy to one registered generated mutation, using
/// the registered mutation capabilities and the deployment's generated target
/// policy as the dependent entities' own AI policy.
///
/// # Errors
///
/// Returns [`AiError::Forbidden`] for an unregistered capability or any
/// refusal. Without a policy every mutation passes.
pub(crate) fn permit_generated_mutation(
    policy: Option<&AiDependentEffectPolicy>,
    catalog: &crate::AiToolCatalog,
    targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    capability_id: &AiToolId,
    execution_policy: AiMutationExecutionPolicy,
) -> Result<(), AiError> {
    let Some(policy) = policy else {
        return Ok(());
    };
    let root = catalog
        .mutation_capability(capability_id)
        .ok_or(AiError::Forbidden)?;
    let registered = catalog
        .mutation_capabilities()
        .map(|capability| mutation_facts(targets, capability, capability.execution_policy()))
        .collect::<Vec<_>>();
    policy
        .permits(
            mutation_facts(targets, root, execution_policy),
            registered.iter().copied(),
        )
        .map_err(|_| AiError::Forbidden)
}

fn mutation_facts<'a>(
    targets: &crate::AiGeneratedGraphqlTargetPolicySet,
    capability: &'a crate::AiGraphqlMutationCapability,
    execution_policy: AiMutationExecutionPolicy,
) -> AiMutationFacts<'a> {
    AiMutationFacts {
        target_id: capability.target_id(),
        entity: capability.generated_entity_name(),
        category: capability.generated_category(),
        execution_policy,
        admitted: targets.allows_mutation_capability(capability),
    }
}

/// Orders execution policies from least to most restrictive.
const fn strictness(policy: AiMutationExecutionPolicy) -> u8 {
    match policy {
        AiMutationExecutionPolicy::Automatic => 0,
        AiMutationExecutionPolicy::ApprovalRequired => 1,
        AiMutationExecutionPolicy::Prohibited => 2,
    }
}
