//! Verified, content-free OpenAI webhook envelope handling.

mod event;
mod headers;
mod limits;
mod payload;
mod signature;
mod verifier;

#[cfg(test)]
mod tests;

pub use event::{OpenAiVerifiedWebhookEvent, OpenAiWebhookEventKind};
pub use headers::OpenAiWebhookHeaders;
pub use limits::OpenAiWebhookVerifierLimits;
pub(crate) use signature::webhook_receipt_identity;
pub use verifier::OpenAiWebhookVerifier;
