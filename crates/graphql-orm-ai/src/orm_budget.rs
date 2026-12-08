//! ORM-backed atomic budget reservations and reconciliation.

mod periods;
mod reconcile;
mod records;
mod reserve;
mod service;
mod settlement;
mod types;
mod usage;
mod validation;

#[cfg(all(test, feature = "sqlite"))]
mod tests_reconciliation;
#[cfg(all(test, feature = "sqlite"))]
mod tests_reservation;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub(crate) use periods::budget_period;
pub use service::OrmAiBudgetService;
pub(crate) use settlement::commit_stranded_reservation;
#[cfg(feature = "provider-openai-core")]
pub(crate) use settlement::commit_uncertain_background_budget;
pub use types::AiBudgetServiceLimits;
pub(crate) use types::BudgetPeriod;
