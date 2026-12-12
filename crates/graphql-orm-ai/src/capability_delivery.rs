//! Provider-neutral capability delivery, loading, and run fencing.

mod active_targets;
mod admission;
mod arguments;
mod authority;
mod broker;
mod broker_loading;
mod broker_search;
mod candidates;
mod constants;
mod continuation;
mod definitions;
mod description;
mod description_examples;
mod dispatch_browse;
mod dispatch_continuation;
mod dispatch_describe;
mod dispatch_discover;
mod dispatch_execute;
mod execution;
mod fingerprints;
mod limits;
mod loaded_binding;
mod operation;
mod refusals;
mod response_bounds;
mod session;
mod session_binding;
mod surface;
mod turn;
mod type_request;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_browse;
#[cfg(test)]
mod tests_continuation;
#[cfg(test)]
mod tests_delivery_surface;
#[cfg(test)]
mod tests_describe;
#[cfg(test)]
mod tests_discovery;
#[cfg(test)]
mod tests_discovery_cache;
#[cfg(test)]
mod tests_entity_roots;
#[cfg(test)]
mod tests_mutations;
#[cfg(test)]
mod tests_static_tools;
#[cfg(test)]
mod tests_subscriptions;
#[cfg(test)]
mod tests_visible_state;

pub use authority::{
    AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY, AiCapabilityAuthorityDecision,
    AiCapabilityAuthorityPolicy, AiCapabilityDiscoveryDecision, AiCapabilityRevocationVersion,
    AiCurrentCapabilityIndex, AiCurrentCapabilityIndexSet,
};
pub use broker::AiCapabilityDiscoveryBroker;
pub use constants::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET,
    AI_CAPABILITY_BROWSE_PAGE_MAXIMUM, AI_CAPABILITY_BROWSE_POLICY_BATCH,
    AI_CAPABILITY_BROWSE_TOOL_ID, AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION,
    AI_CAPABILITY_DESCRIBE_TOOL_ID, AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
    AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID,
    AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS, AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES,
    AI_CAPABILITY_MAXIMUM_CONTINUATIONS,
};
pub use continuation::AiCapabilityContinuation;
pub use definitions::{capability_broker_definitions, capability_provider_alias};
pub use description::{AiCapabilityDescribedOperation, AiCapabilityDescription};
pub use execution::AiCapabilityExecution;
pub use limits::{AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode};
pub use loaded_binding::AiLoadedCapabilityBinding;
pub use operation::AiCapabilityBrokerOperation;
pub use refusals::{
    AI_CAPABILITY_CONSEQUENTIAL_UNROUTED, AI_CAPABILITY_DISCOVERY_TOO_BROAD,
    AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
    AI_CAPABILITY_SUBSCRIPTION_UNROUTED, AI_CAPABILITY_TYPE_UNKNOWN,
};
pub use session::{AiCapabilityBrokerAmplification, AiCapabilityBrokerSession};
pub use session_binding::{AiCapabilityRunBinding, AiProviderCapabilitySessionBinding};
pub use surface::{
    AiCapabilityDeliveryDecision, AiCapabilityDeliverySurface, capability_definition_bytes,
    plan_capability_delivery, prepare_capability_delivery_surface,
    prepare_client_deferred_continuation, select_capability_delivery_mode,
};
pub use turn::AiCapabilityDeliveryTurn;
pub use type_request::AiCapabilityTypeRequest;

pub(crate) use active_targets::ActiveCapabilityTargets;
pub(crate) use definitions::{fixed_broker_execute_fingerprint, is_broker_surface_definition};
pub(crate) use response_bounds::{
    BROWSE_BYTES_EXCEEDED, DESCRIBE_BYTES_EXCEEDED, DESCRIPTION_SIGNATURES_BYTES_EXCEEDED,
    DISCOVERY_BYTES_EXCEEDED, TYPE_PAGE_BYTES_EXCEEDED, bound_metadata,
};
pub(crate) use surface::AiCapabilityOfferingPlanGuard;
