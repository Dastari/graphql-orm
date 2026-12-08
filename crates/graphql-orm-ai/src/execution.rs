//! Authenticated application GraphQL execution contracts.

mod binding;
mod bridge;
mod executor;
mod provenance;
mod request;
mod targets;

pub use binding::{AiRegisteredToolExecutionBinding, AiRegisteredToolExecutionKind};
pub use bridge::AuthenticatedToolBridge;
pub use executor::{AuthenticatedGraphqlExecutor, GraphqlRequestContextFactory};
pub use provenance::AiToolExecutionProvenance;
pub use request::{
    GraphqlInvocationContext, GraphqlRequestContext, ToolGraphqlRequest, ToolGraphqlResponse,
};
pub use targets::{
    GraphqlExecutionTarget, GraphqlExecutionTargetClass, GraphqlExecutionTargetRegistry,
};
