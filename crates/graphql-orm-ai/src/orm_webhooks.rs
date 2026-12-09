//! Durable idempotent intake for verified provider webhook envelopes.

#![cfg(feature = "provider-openai-core")]

mod policy;
mod service;
mod types;

#[cfg(all(test, feature = "sqlite"))]
mod tests_intake;
#[cfg(all(test, feature = "sqlite"))]
mod tests_policy_and_schema;
#[cfg(all(test, feature = "sqlite"))]
mod tests_support;

pub(crate) use policy::with_provider_webhook_receipt_policy;
pub use service::OrmAiProviderWebhookReceiptService;
pub use types::{AiProviderWebhookReceiptOutcome, AiTrustedWorkerEntityFallback};
