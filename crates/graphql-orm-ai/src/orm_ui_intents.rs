//! Fenced persistence of exact schema-validated UI-intent suggestions.

mod envelope;
mod limits;
mod service;
mod support;

#[cfg(all(test, feature = "sqlite"))]
mod tests;

pub use limits::AiUiIntentDeliveryLimits;
pub use service::OrmAiUiIntentDeliveryService;
