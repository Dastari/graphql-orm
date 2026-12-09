//! Closed native approval checkpoint proofs. Prior callback effects are never replay work.

mod adopt_outcome;
mod adopt_turn;
mod completed_turn;
mod outcome_persist;
mod outcome_validation;
mod source_persist;
mod source_validation;
mod support;
mod types;

#[cfg(test)]
mod tests;

pub(super) use types::{NativeApprovalSource, OUTCOME_KIND, SOURCE_KIND};
