use time::Duration;

use crate::persistence::{AiBudgetCounterRecord, AiBudgetPolicyRecord};
use crate::{AiBudgetAmounts, AiError};

/// Deployment-owned hard limits for the durable budget service.
///
/// GraphQL-managed policies may only narrow these values. They cannot increase
/// the maximum size or lifetime of one provider reservation, accept an old
/// principal resolution, or cause an unbounded policy query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiBudgetServiceLimits {
    pub(super) maximum_per_call: AiBudgetAmounts,
    pub(super) maximum_reservation_lifetime: Duration,
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_applicable_policies: usize,
    pub(super) maximum_transaction_retries: usize,
}

impl AiBudgetServiceLimits {
    /// Creates validated deployment hard limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when calls cannot reserve one
    /// run, durations are not positive, the policy bound is outside `1..=256`,
    /// or more than 16 serialization retries are requested.
    pub fn new(
        maximum_per_call: AiBudgetAmounts,
        maximum_reservation_lifetime: Duration,
        maximum_principal_age: Duration,
        maximum_applicable_policies: usize,
        maximum_transaction_retries: usize,
    ) -> Result<Self, AiError> {
        if maximum_per_call.runs == 0
            || !maximum_reservation_lifetime.is_positive()
            || !maximum_principal_age.is_positive()
            || !(1..=256).contains(&maximum_applicable_policies)
            || maximum_transaction_retries > 16
        {
            return Err(AiError::InvalidConfiguration(
                "invalid deployment budget service limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_per_call,
            maximum_reservation_lifetime,
            maximum_principal_age,
            maximum_applicable_policies,
            maximum_transaction_retries,
        })
    }

    /// Returns the deployment maximum for one provider call.
    pub const fn maximum_per_call(&self) -> AiBudgetAmounts {
        self.maximum_per_call
    }

    /// Returns the maximum number of simultaneously applicable policies.
    pub const fn maximum_applicable_policies(&self) -> usize {
        self.maximum_applicable_policies
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BudgetPeriod {
    pub(crate) key: String,
    pub(crate) started_at: i64,
    pub(crate) ends_at: i64,
}

#[derive(Clone, Debug)]
pub(super) struct CounterPlan {
    pub(super) policy: AiBudgetPolicyRecord,
    pub(super) period: BudgetPeriod,
    pub(super) existing: Option<AiBudgetCounterRecord>,
    pub(super) next_reserved: AiBudgetAmounts,
    pub(super) committed: AiBudgetAmounts,
}
