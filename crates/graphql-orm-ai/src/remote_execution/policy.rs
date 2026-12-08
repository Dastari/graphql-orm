use time::Duration;

use crate::{AiToolOperationKind, ToolExecutionError};

/// Maximum lifetime contract for authority minted for one private remote
/// GraphQL invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRemoteGraphqlExecutionLimits {
    authority_lifetime: Duration,
    maximum_principal_age: Duration,
}

impl AiRemoteGraphqlExecutionLimits {
    /// Creates bounded delegated-authority and principal-freshness limits.
    ///
    /// # Errors
    ///
    /// Returns [`ToolExecutionError::InvalidTarget`] unless both limits are
    /// positive and no greater than one hour.
    pub fn new(
        authority_lifetime: Duration,
        maximum_principal_age: Duration,
    ) -> Result<Self, ToolExecutionError> {
        if !authority_lifetime.is_positive()
            || authority_lifetime > Duration::hours(1)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
        {
            return Err(ToolExecutionError::InvalidTarget);
        }
        Ok(Self {
            authority_lifetime,
            maximum_principal_age,
        })
    }

    /// Maximum lifetime requested from the deployment issuer.
    pub const fn authority_lifetime(self) -> Duration {
        self.authority_lifetime
    }

    /// Maximum accepted age of the freshly resolved principal.
    pub const fn maximum_principal_age(self) -> Duration {
        self.maximum_principal_age
    }
}

/// Operation classes a private remote adapter may delegate.
///
/// This is a host configuration ceiling, not tool authorization or approval.
/// The authenticated runtime must still admit each exact registered tool under
/// current policy and enforce its mutation execution and approval fences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiRemoteGraphqlOperationPolicy {
    /// Preserve the default read-only remote execution boundary.
    #[default]
    QueriesOnly,
    /// Also admit exact registered static and generated mutations.
    /// Subscriptions and internal operations remain denied.
    RegisteredQueriesAndMutations,
}

impl AiRemoteGraphqlOperationPolicy {
    pub(super) fn permits(self, kind: AiToolOperationKind) -> bool {
        kind == AiToolOperationKind::Query
            || (self == Self::RegisteredQueriesAndMutations
                && kind == AiToolOperationKind::Mutation)
    }
}
