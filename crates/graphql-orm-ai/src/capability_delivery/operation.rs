//! Frozen broker operations and their tool identifiers.

use serde::{Deserialize, Serialize};

use super::constants::{
    AI_CAPABILITY_BROWSE_TOOL_ID, AI_CAPABILITY_DESCRIBE_TOOL_ID,
    AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID,
    AI_CAPABILITY_EXECUTE_TOOL_ID,
};
use crate::AiToolId;

/// One frozen capability-broker meta-operation.
///
/// The five operations are the complete crate-owned broker surface. Resolving
/// an operation from a tool identifier is discovery, not authorization: every
/// dispatch still rehydrates the principal, reapplies current host policy and,
/// for [`Self::Execute`] only, passes through ordinary resolver authorization.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiCapabilityBrokerOperation {
    /// Bounded authority-neutral search over the current compact index.
    Discover,
    /// Bounded hierarchical listing of the current compact index.
    Browse,
    /// Load one exact current capability and return its planning contract.
    Describe,
    /// Expand one named type of a loaded capability's signature.
    DescribeType,
    /// Execute one previously loaded exact capability through a closed plan.
    Execute,
}

impl AiCapabilityBrokerOperation {
    /// Resolves the frozen broker operation for one stable tool identifier.
    ///
    /// Returns `None` for every ordinary registered capability.
    pub fn from_tool_id(tool_id: &AiToolId) -> Option<Self> {
        match tool_id.as_str() {
            AI_CAPABILITY_DISCOVER_TOOL_ID => Some(Self::Discover),
            AI_CAPABILITY_BROWSE_TOOL_ID => Some(Self::Browse),
            AI_CAPABILITY_DESCRIBE_TOOL_ID => Some(Self::Describe),
            AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID => Some(Self::DescribeType),
            AI_CAPABILITY_EXECUTE_TOOL_ID => Some(Self::Execute),
            _ => None,
        }
    }

    /// Frozen stable tool identifier for this operation.
    pub const fn tool_id(self) -> &'static str {
        match self {
            Self::Discover => AI_CAPABILITY_DISCOVER_TOOL_ID,
            Self::Browse => AI_CAPABILITY_BROWSE_TOOL_ID,
            Self::Describe => AI_CAPABILITY_DESCRIBE_TOOL_ID,
            Self::DescribeType => AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
            Self::Execute => AI_CAPABILITY_EXECUTE_TOOL_ID,
        }
    }

    /// Whether this operation can reach an application resolver.
    ///
    /// Only [`Self::Execute`] can. Discovery, browse, describe and
    /// describe-type return bounded authority-neutral metadata and grant no
    /// execution authority.
    pub const fn reaches_resolver(self) -> bool {
        matches!(self, Self::Execute)
    }
}
