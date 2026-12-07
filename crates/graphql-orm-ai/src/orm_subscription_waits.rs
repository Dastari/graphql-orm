//! Protected generated-ORM persistence for bounded subscription waits.

mod adapters;
mod adoption;
mod auth;
mod claiming;
mod outcomes;
mod processing;
mod registration;
mod service;
mod support;
mod types;

#[cfg(test)]
mod tests_claim_quarantine;
#[cfg(test)]
mod tests_conditions;
#[cfg(all(test, feature = "sqlite"))]
mod tests_lifecycle;
#[cfg(test)]
mod tests_support;

pub use adapters::{AiSubscriptionCheckpointAdopter, AiSupervisedSubscriptionCheckpointControl};
pub use service::OrmAiSubscriptionWaitService;
pub use types::{
    AiRegisteredSubscriptionWait, AiSubscriptionWaitClaim, AiSubscriptionWaitLimits,
    AiSubscriptionWaitRegistrationContext, AiSubscriptionWaitWorkerOutcome,
};
