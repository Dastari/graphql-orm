//! Protected generated-ORM persistence for bounded subscription waits.

mod adapters;
mod admission;
mod adoption;
mod auth;
mod capability;
mod claiming;
mod conditions;
mod outcomes;
mod processing;
mod protected;
mod registration;
mod service;
mod support;
mod types;

#[cfg(test)]
mod tests;

pub use adapters::{AiSubscriptionCheckpointAdopter, AiSupervisedSubscriptionCheckpointControl};
pub use admission::{AiSubscriptionResultRefusal, AiWithheldSubscriptionResult};
pub use capability::orm_subscription_capability_options;
pub(crate) use protected::ProtectedWaitOutcome;
pub use service::OrmAiSubscriptionWaitService;
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use tests::BrokeredReplayFixture;
pub use types::{
    AiRegisteredSubscriptionWait, AiSubscriptionWaitClaim, AiSubscriptionWaitLimits,
    AiSubscriptionWaitRegistrationContext, AiSubscriptionWaitWorkerOutcome,
};
