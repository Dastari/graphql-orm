//! ORM-backed protected proposal staging and human review.

mod outcome;
mod review;
mod service;
mod staging;
mod types;
mod validation;

#[cfg(all(test, feature = "sqlite"))]
mod tests;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub use service::OrmAiProposalService;
pub use types::{AiPersistedProposal, AiProposalServiceLimits};
