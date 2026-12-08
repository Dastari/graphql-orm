//! ORM-backed protected proposal staging and human review.

mod outcome;
mod persist;
mod review;
mod service;
mod support;
mod types;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub use service::OrmAiProposalService;
pub use types::{AiPersistedProposal, AiProposalServiceLimits};
