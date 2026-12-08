use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{AiToolDescriptor, AiToolId, ToolMaturity};

/// Persisted policy binding for one exact descriptor fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolPolicyBinding {
    /// Stable tool ID.
    pub tool_id: AiToolId,
    /// Reviewed descriptor fingerprint.
    pub fingerprint: String,
    /// Explicit enablement.
    pub enabled: bool,
}

/// Scope tool policy. Absence always means disabled.
#[derive(Clone, Debug)]
pub struct AiToolPolicySet {
    maximum_maturity: ToolMaturity,
    bindings: BTreeMap<AiToolId, AiToolPolicyBinding>,
}

impl AiToolPolicySet {
    /// Creates an empty, default-deny policy with a deployment/scope maturity
    /// ceiling.
    pub fn new(maximum_maturity: ToolMaturity) -> Self {
        Self {
            maximum_maturity,
            bindings: BTreeMap::new(),
        }
    }

    /// Adds/replaces an explicit policy binding.
    pub fn bind(&mut self, binding: AiToolPolicyBinding) {
        self.bindings.insert(binding.tool_id.clone(), binding);
    }

    /// Returns whether the exact current descriptor is enabled within the
    /// maturity ceiling.
    pub fn allows(&self, descriptor: &AiToolDescriptor) -> bool {
        descriptor.maturity <= self.maximum_maturity
            && self.bindings.get(&descriptor.id).is_some_and(|binding| {
                binding.enabled && binding.fingerprint == descriptor.fingerprint
            })
    }
}
