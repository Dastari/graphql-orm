//! Crate-owned runtime recovery epochs and restore closure.
//!
//! The epoch ledger decides whether this deployment may open the runtime,
//! grant or use run leases, or consume approvals. Its deployment-local marker
//! is excluded from portable backups, so a store restored from a portable
//! backup is closed until this service records a new epoch. A file-level
//! restore carries that marker with the rows; a host-held
//! [`AiRuntimeEpochAnchor`] detects it.

mod acknowledge;
mod anchor;
mod closure;
mod fence;
mod ledger;
mod reconcile;
mod service;
mod types;

#[cfg(test)]
mod test_epochs;
#[cfg(all(test, feature = "sqlite"))]
mod tests_anchor;
#[cfg(all(test, feature = "sqlite"))]
mod tests_epochs_and_upgrade;
#[cfg(all(test, feature = "sqlite"))]
mod tests_restore_and_fencing;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub use anchor::{AiRuntimeEpochAnchor, AiRuntimeEpochAnchorStore};
#[allow(unused_imports)]
pub(crate) use fence::RUNTIME_EPOCH_NOT_LIVE;
#[cfg_attr(not(feature = "provider-openai-core"), allow(unused_imports))]
pub(crate) use fence::require_gate_epoch;
pub(crate) use fence::{gate_admits_lease, is_epoch_not_live, require_live_epoch};
pub use service::OrmAiRuntimeRecoveryService;
#[cfg(test)]
pub(crate) use test_epochs::open_test_epoch;
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use test_epochs::{advance_test_epoch, close_test_epoch};
pub use types::{AiAppliedRestore, AiRuntimeClosureCounts};
