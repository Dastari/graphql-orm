//! Value types, configuration limits, and state proofs for OpenAI background execution.

mod claim;
mod limits;
mod outcomes;
mod retrieval_route;
mod submission;

pub use claim::AiOpenAiBackgroundReconciliationClaim;
pub(super) use claim::MatchedBackgroundReceipt;
pub use limits::{
    AiOpenAiBackgroundReconciliationLimits, AiOpenAiBackgroundReconciliationWindows,
    AiOpenAiBackgroundRetrievalLimits,
};
pub(super) use limits::{
    MAXIMUM_BACKGROUND_PRINCIPAL_AGE, MAXIMUM_STORED_RESPONSE_WINDOW,
    MAXIMUM_TEMPORARY_RESPONSE_WINDOW,
};
pub(super) use outcomes::BackgroundRetrievalFailureDisposition;
pub use outcomes::{
    AiOpenAiBackgroundRetrievalAttempt, AiOpenAiBackgroundRetrievalFailure,
    AiOpenAiBackgroundRetrievalObservation, AiOpenAiBackgroundTerminalOutcome,
};
pub use retrieval_route::AiOpenAiBackgroundRetrievalRoute;
pub use submission::AiOpenAiBackgroundSubmission;
pub(super) use submission::BackgroundSubmissionState;
