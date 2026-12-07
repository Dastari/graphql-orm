//! Provider-neutral capability delivery, loading, and run fencing.

mod arguments;
mod authority;
mod binding;
mod broker;
mod broker_dispatch;
mod contracts;
mod limits;
mod session;
mod surface;
mod turn;

#[cfg(test)]
mod tests_broker_v2_and_static;
#[cfg(test)]
mod tests_cache_and_drift;
#[cfg(test)]
mod tests_delivery_surface;
#[cfg(test)]
mod tests_discovery_authority;
#[cfg(test)]
mod tests_support;

pub use arguments::{
    AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
    AI_CAPABILITY_TYPE_UNKNOWN,
};
pub use authority::{
    AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY, AI_CAPABILITY_DISCOVERY_TOO_BROAD,
    AiCapabilityAuthorityDecision, AiCapabilityAuthorityPolicy, AiCapabilityDiscoveryDecision,
    AiCurrentCapabilityIndex, AiCurrentCapabilityIndexSet,
};
pub use binding::{
    AiCapabilityRunBinding, AiLoadedCapabilityBinding, AiProviderCapabilitySessionBinding,
};
pub use broker::AiCapabilityDiscoveryBroker;
pub use contracts::{
    AiCapabilityDescribedOperation, AiCapabilityDescription, AiCapabilityExecution,
    AiCapabilityTypeRequest,
};
pub use limits::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_DESCRIBE_TOOL_ID,
    AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID,
    AI_CAPABILITY_EXECUTE_TOOL_ID, AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS,
    AiCapabilityBrokerOperation, AiCapabilityDeliveryDecision, AiCapabilityDeliveryLimits,
    AiCapabilityDeliveryMode, capability_definition_bytes, capability_provider_alias,
};
pub use session::{AiCapabilityBrokerAmplification, AiCapabilityBrokerSession};
pub(crate) use surface::AiCapabilityOfferingPlanGuard;
pub use surface::{
    AiCapabilityDeliverySurface, capability_broker_definitions, plan_capability_delivery,
    prepare_capability_delivery_surface, prepare_client_deferred_continuation,
    select_capability_delivery_mode,
};
pub use turn::AiCapabilityDeliveryTurn;
