#![warn(missing_docs)]
// Allow enough query depth to monomorphize the stacked Hive/Ntex middleware
// service type (`ByteRouteMiddleware` + `RequestIdentifiersService` +
// `PluginService`) during codegen.
#![recursion_limit = "256"]
//! Project-neutral federated GraphQL router.
//!
//! The public surface uses router-owned configuration, error, and graph
//! identity types. Federation composition and execution types stay private.

mod admin;
#[cfg(feature = "auth-agql")]
mod agql;
mod auth;
mod byte_route;
mod cache_memory;
mod config;
mod containment;
mod continuation;
mod deadlines;
mod document_limits;
mod drain;
mod federation;
mod file_config;
mod flattening;
/// Bearer-authentication fuzz and corpus harnesses (#726); tests and
/// `--cfg graphql_orm_router_fuzzing` builds only, never a dependant's generic
/// `--cfg fuzzing` build.
#[cfg(any(test, graphql_orm_router_fuzzing))]
#[doc(hidden)]
pub mod fuzzing;
mod http_body;
mod jwt;
mod lifecycle;
mod metrics;
mod nesting;
mod network;
mod node_lookup;
mod outcome;
mod persisted;
mod plan_limits;
mod request_body;
mod server;
mod subgraph_errors;
mod subscription_continuity;
mod subscriptions;
mod transport;
mod type_expansion;
mod validation_work;

pub use byte_route::ByteRoute;
pub use config::{
    AdminConfig, RequestLimits, RouterBuilder, RouterConfig, RouterLogLevel, RouterTelemetryConfig,
    StaticSubgraph, SubscriptionConfig, TrustedSubgraph,
};
pub use continuation::{ContinuationClient, ContinuationError, ContinuationPage};
pub use deadlines::OperationDeadline;
pub use file_config::RouterFileConfig;
pub use server::{ActiveGraphIdentity, PreparedRouter, run, run_with_listener};
pub use subgraph_errors::{SubgraphErrorLogConfig, SubgraphErrorLogMessage, SubgraphErrorMasking};

use thiserror::Error;

/// Stable category for a public router failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RouterErrorKind {
    /// Programmatic or file configuration failed validation.
    InvalidConfiguration,
    /// An SDL endpoint could not provide a valid bounded response.
    SchemaFetch,
    /// Federation composition rejected the complete candidate graph.
    Composition,
    /// The federation executor could not construct the candidate runtime.
    Runtime,
    /// The private persisted-document snapshot failed verification.
    PersistedDocuments,
    /// Protocol authorization metadata is missing, stale, or ambiguous.
    AuthorizationMetadata,
    /// A dynamic destination violated its outbound network trust policy.
    NetworkPolicy,
    /// Dynamic registration identity, metadata, or admission was rejected.
    Registration,
    /// The public listener or server lifecycle failed.
    Server,
}

/// Router-owned error that does not expose federation-engine types.
#[derive(Debug, Error)]
#[error("{message}")]
pub struct RouterError {
    kind: RouterErrorKind,
    message: String,
}

impl RouterError {
    pub(crate) fn new(kind: RouterErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Returns the stable failure category.
    pub fn kind(&self) -> RouterErrorKind {
        self.kind
    }
}
#[cfg(feature = "auth-agql")]
pub use agql::{AgqlAuthenticationProvider, AgqlScopeMatcher};
pub use auth::{
    AuthenticatedPrincipal, AuthenticationError, AuthenticationErrorKind, AuthenticationProvider,
    ExactScopeMatcher, ScopeMatcher,
};
pub use jwt::{
    AuthenticationClock, JwksAuthenticationConfig, JwksAuthenticationProvider, JwsAlgorithm,
    LegacyScopeClaims, RoleScopeCatalogueConfig, SystemAuthenticationClock,
};
pub use lifecycle::{
    RouterHandle, RouterStatus, SchemaRefreshOutcome, SubgraphRuntimeState, SubgraphSourceKind,
    SubgraphStatus,
};
pub use metrics::{ByteRouteMetricsSnapshot, RouterMetricsSnapshot};
pub use network::{HostResolver, NetworkCidr, NetworkPolicy, SystemHostResolver};
pub use node_lookup::{DEFAULT_MAX_NODES, NODE_SUBGRAPH_NAME, NodeLookupConfig};
