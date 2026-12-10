use crate::AiError;

use super::set::AiRuleConstraints;

/// Deployment-owned hard bounds for hierarchy resolution and GraphQL writes.
///
/// The deployment ceiling is immutable process configuration and cannot be
/// introduced or widened through GraphQL.
#[derive(Clone, Debug)]
pub struct AiRuleDeploymentLimits {
    maximum_hierarchy_depth: usize,
    ceiling: AiRuleConstraints,
}

impl AiRuleDeploymentLimits {
    /// Creates validated deployment rule limits.
    ///
    /// # Errors
    ///
    /// Returns an error unless depth is in `1..=16` and the ceiling is valid.
    pub fn new(
        maximum_hierarchy_depth: usize,
        ceiling: AiRuleConstraints,
    ) -> Result<Self, AiError> {
        if !(1..=16).contains(&maximum_hierarchy_depth) {
            return Err(AiError::InvalidConfiguration(
                "invalid rule hierarchy depth".to_owned(),
            ));
        }
        ceiling.validate()?;
        Ok(Self {
            maximum_hierarchy_depth,
            ceiling,
        })
    }

    /// Maximum broad-to-specific layers.
    pub const fn maximum_hierarchy_depth(&self) -> usize {
        self.maximum_hierarchy_depth
    }

    /// Immutable deployment constraint ceiling.
    pub fn ceiling(&self) -> &AiRuleConstraints {
        &self.ceiling
    }
}
