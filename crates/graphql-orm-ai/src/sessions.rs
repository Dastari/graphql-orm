//! Bounded per-user session GraphQL contract.

mod bootstrap;
mod context;
mod inputs;
mod mutation_root;
mod query_root;
mod service;
mod views;

pub use bootstrap::{
    AiConversationBootstrap, AiConversationProviderActivitySummary, AiConversationRunSummary,
    AiConversationToolCallSummary,
};
pub use inputs::{
    AiScopeInput, AiSessionTitleActor, CreateAiSessionInput, RenameAiSessionInput,
    SendAiMessageInput, SendAiMessagePayload,
};
pub use mutation_root::AiMutationRoot;
pub use query_root::AiQueryRoot;
pub use service::AiSessionService;
pub use views::{
    AiMessageBlockView, AiMessageConnection, AiMessageEdge, AiMessageView, AiSessionActivity,
    AiSessionActivitySnapshot, AiSessionActivityState, AiSessionConnection, AiSessionEdge,
    AiSessionEventPage, AiSessionEventView, AiSessionView,
};
