use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AiError, GraphqlExecutionTargetId};

use super::types::{AiDependentEffect, invalid, valid_name};

const MAXIMUM_EFFECTS_PER_ROOT: usize = 256;

/// Effect-aware AI policy for generated delete roots.
///
/// The policy holds the host's declaration of what each delete root does to
/// other entities. Install it with
/// [`crate::AiRuntimeBuilder::dependent_effect_policy`]. From then on every
/// generated `Delete` or `DeleteMany` capability is checked before it is
/// prepared, preauthorized, approved or executed:
///
/// - a root with no declaration is refused, because its dependents are
///   unproven. Declare an empty effect set for a root that has none;
/// - each declared delete effect needs the dependent entity's own generated
///   `Delete` capability, and each set-null effect its own generated `Update`
///   capability, registered and admitted by the generated target policy;
/// - the dependent's execution policy must be no stricter than the root's:
///   an automatic root needs automatic dependents, and an approval-required
///   root accepts automatic or approval-required dependents. A dependent
///   entity whose own operation is prohibited or absent refuses the root;
/// - with [`Self::with_maximum_dependent_rows`], each effect must declare a
///   row bound no larger than the ceiling.
///
/// Nothing is inherited from the root: an allowed root never makes a
/// dependent effect allowed.
///
/// # What this proves and does not prove
///
/// Declarations are checked against the ORM's physical dependency graph and
/// locked row plan before writes. The executor must implement
/// [`crate::AuthenticatedGraphqlExecutor::execute_registered_with_effect_guard`]
/// and attach the supplied guard to request data. Unsupported execution paths,
/// unknown dependencies and effects not modeled by that planner refuse. Physical
/// opt-out and bulk deletes refuse rather than trusting host declarations.
///
/// The policy is an AI decision made before execution. It is independent of,
/// and never replaces, GraphQL entity, row and field authorization: the ORM
/// still authorizes the root and every dependent write it plans, and still
/// rolls the whole delete back when any of them is refused. Reviewed static
/// mutation tools are host-authored documents and are not covered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiDependentEffectPolicy {
    roots: BTreeMap<GraphqlExecutionTargetId, BTreeMap<String, Vec<AiDependentEffect>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) maximum_dependent_rows: Option<u32>,
}

impl AiDependentEffectPolicy {
    /// Creates a policy with no declared root. Installed as is, it refuses
    /// every generated delete.
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares the complete dependent effect set of deleting `root_entity`
    /// on one logical target. An empty set declares that the delete touches
    /// no other entity.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an invalid entity name
    /// or more than 256 effects, and [`AiError::AlreadyExists`] when the root
    /// is already declared for the target.
    pub fn declare_delete(
        mut self,
        target_id: GraphqlExecutionTargetId,
        root_entity: impl Into<String>,
        effects: impl IntoIterator<Item = AiDependentEffect>,
    ) -> Result<Self, AiError> {
        let root_entity = root_entity.into();
        let mut effects = effects.into_iter().collect::<Vec<_>>();
        if !valid_name(&root_entity) || effects.len() > MAXIMUM_EFFECTS_PER_ROOT {
            return Err(invalid("dependent effect declaration is invalid"));
        }
        effects.sort();
        effects.dedup();
        let roots = self.roots.entry(target_id).or_default();
        if roots.contains_key(&root_entity) {
            return Err(AiError::AlreadyExists(root_entity));
        }
        roots.insert(root_entity, effects);
        Ok(self)
    }

    /// Refuses any effect that declares no row bound or one above `maximum`.
    #[must_use]
    pub const fn with_maximum_dependent_rows(mut self, maximum: u32) -> Self {
        self.maximum_dependent_rows = Some(maximum);
        self
    }

    /// Declared effect set of one delete root, or `None` when undeclared.
    pub fn declared_effects(
        &self,
        target_id: &GraphqlExecutionTargetId,
        root_entity: &str,
    ) -> Option<&[AiDependentEffect]> {
        self.roots
            .get(target_id)?
            .get(root_entity)
            .map(Vec::as_slice)
    }

    /// Deterministic fingerprint of the complete declaration.
    pub fn fingerprint(&self) -> String {
        let encoded = serde_json::to_vec(self)
            .expect("a dependent effect policy contains only serializable public names");
        hex::encode(Sha256::digest(encoded))
    }
}
