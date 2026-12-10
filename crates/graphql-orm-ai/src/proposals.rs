//! AI-owned structured proposal staging contracts.

mod catalog;
mod descriptor;
mod graphql;
mod service;
mod types;

#[cfg(test)]
mod tests;

pub use catalog::AiProposalCatalog;
pub use descriptor::{
    AiProposalDraft, AiProposalTypeDescriptor, AiProposalTypeId, ValidatedAiProposal,
};
pub use graphql::{AiProposalMutationRoot, AiProposalQueryRoot};
pub use service::{
    AiProposalAccessPolicy, AiProposalAction, AiProposalAppliedOutcome, AiProposalOutcomeRecorder,
    AiProposalService,
};
pub use types::{
    AiProposalConnection, AiProposalEdge, AiProposalReviewDecision, AiProposalView,
    ReviewAiProposalInput,
};
