//! Closed replay-source contracts for bounded durable subscription waits.
//!
//! Semantic capability discovery and plan/document compilation remain owned
//! by `graphql-orm-ai-tool-profiles`. This module binds those compiled values
//! to deployment-registered replay sources; registration is never authority.

mod descriptor;
mod event;
mod registry;
mod source;
mod validation;

#[cfg(test)]
mod tests;

pub use descriptor::AiReplayableSubscriptionSourceDescriptor;
pub use event::{AiReplayableSubscriptionEvent, AiSubscriptionReplayPosition};
pub use registry::AiReplayableSubscriptionSourceRegistry;
pub(crate) use registry::AiResolvedReplaySource;
pub use source::{
    AiReplayableSubscriptionOpenRequest, AiReplayableSubscriptionSource,
    AiReplayableSubscriptionSourceItem, AiReplayableSubscriptionStream, AiSubscriptionSourceError,
};
