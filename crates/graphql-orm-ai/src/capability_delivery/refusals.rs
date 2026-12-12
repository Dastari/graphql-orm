//! Stable refusal messages and their errors.

use crate::AiError;

/// Stable [`AiError::InvalidInput`] message returned when one discovery query
/// matches more entries than the broker's configured
/// [`AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`](super::AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations).
///
/// The model should narrow the query. The refusal depends only on how many
/// entries match, permitted or not, and is decided before any policy call.
pub const AI_CAPABILITY_DISCOVERY_TOO_BROAD: &str =
    "capability discovery query matches too many capabilities; narrow the query";

/// Safe [`AiError::InvalidInput`] message for a broker selection this run does
/// not hold: an identifier discovery never returned to it, an unknown or
/// expired `loadedReference`, or lost process-local broker state.
///
/// The model-facing code is `selection_stale`
/// ([`crate::AiApplicationToolFailureCode::SelectionStale`]). It says nothing
/// about whether the named capability exists, so it cannot be used to probe
/// for capabilities the current principal cannot see.
pub const AI_CAPABILITY_SELECTION_STALE: &str = "broker capability selection is stale";

/// Safe [`AiError::InvalidInput`] message for a broker execute that resolved
/// to a generated mutation on a path that cannot route consequential calls.
///
/// The model-facing code is `invalid_arguments` with a fixed correction:
/// nothing was executed and this run cannot request the change. Only a
/// classified supervised coordinator routes brokered mutations.
pub const AI_CAPABILITY_CONSEQUENTIAL_UNROUTED: &str =
    "broker capability requires a classified coordinator";

/// Safe [`AiError::InvalidInput`] message for a broker execute that resolved
/// to a generated subscription on a path that does not register durable
/// waits.
///
/// The model-facing code is `invalid_arguments` with a fixed correction:
/// nothing waited or ran. A brokered subscription becomes a wait only when
/// the host routes the call to
/// [`crate::OrmAiSubscriptionWaitService::register_wait`]
/// ([`AiCapabilityBrokerSession::holds_loaded_subscription`](super::AiCapabilityBrokerSession::holds_loaded_subscription)); both
/// coordinators' read paths refuse it.
pub const AI_CAPABILITY_SUBSCRIPTION_UNROUTED: &str =
    "broker capability requires a durable subscription wait";

/// Safe [`AiError::InvalidInput`] message for a selection the run does hold
/// whose index, schema, catalogue, entry, capability or policy fingerprint no
/// longer matches the current published state.
///
/// The model-facing code is `capability_stale`
/// ([`crate::AiApplicationToolFailureCode::CapabilityStale`]): the earlier
/// candidate, planning contract and `loadedReference` are void, and the model
/// must discover and describe again. It is reported only for a candidate the
/// current principal was already shown or a capability it already loaded, so
/// it reveals no capability the principal could not see.
pub const AI_CAPABILITY_STALE: &str = "broker capability is stale";

/// Safe [`AiError::InvalidInput`] message for a `describe_type` or `execute`
/// call whose `operation` is not one the loaded capability's description
/// returned, or that omits it where the capability has several.
///
/// The model-facing code is `invalid_arguments` with a fixed correction. It
/// is reported only for a capability the run holds, after its loaded
/// reference was matched, and names no operation.
pub const AI_CAPABILITY_OPERATION_INVALID: &str =
    "broker capability operation is not one the description returned";

/// Safe [`AiError::InvalidInput`] message for a `describe_type` call naming a
/// type the loaded operation's signature does not define.
///
/// The model-facing code is `invalid_arguments` with a fixed correction.
pub const AI_CAPABILITY_TYPE_UNKNOWN: &str =
    "broker capability type is not defined by the signature";

pub(super) fn stale_selection() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_SELECTION_STALE.to_owned())
}

pub(super) fn stale_capability() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_STALE.to_owned())
}

pub(super) fn invalid_operation() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_OPERATION_INVALID.to_owned())
}

pub(super) fn malformed_broker_arguments() -> AiError {
    AiError::InvalidInput("broker arguments are invalid".to_owned())
}
