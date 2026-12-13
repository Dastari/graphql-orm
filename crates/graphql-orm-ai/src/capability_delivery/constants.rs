//! Frozen broker tool identifiers, protocol versions and fixed bounds.

/// Frozen broker tool identifier for bounded capability discovery.
pub const AI_CAPABILITY_DISCOVER_TOOL_ID: &str = "graphql.capabilities.discover";

/// Frozen broker tool identifier for loading one exact capability contract.
pub const AI_CAPABILITY_DESCRIBE_TOOL_ID: &str = "graphql.capabilities.describe";

/// Frozen broker tool identifier for executing one loaded exact capability.
pub const AI_CAPABILITY_EXECUTE_TOOL_ID: &str = "graphql.capabilities.execute";

/// Frozen broker tool identifier for expanding one named type of a loaded
/// capability's signature (broker version 2).
pub const AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID: &str = "graphql.capabilities.describe_type";

/// Frozen broker tool identifier for browsing the current capabilities by
/// hierarchy: namespace, capability, operation (broker version 3).
pub const AI_CAPABILITY_BROWSE_TOOL_ID: &str = "graphql.capabilities.browse";

/// Current broker protocol version.
///
/// Version 2 adds the `describe_type` operation, returns compact typed
/// signatures from `describe` instead of the plan schema, discovers one
/// entity capability per entity, and takes the entity's `operation` at
/// `describe_type` and `execute`. Version 3 adds the `browse` operation and
/// continuation handles on `execute`. The version is hashed into the fixed
/// broker definitions and every fixed-broker session binding, so a session
/// bound under an earlier version rebinds once.
pub const AI_CAPABILITY_BROKER_VERSION: u16 = 3;

/// Most continuation handles one broker session retains. The oldest handle
/// is dropped first; a dropped handle is a stale selection.
pub const AI_CAPABILITY_MAXIMUM_CONTINUATIONS: usize = 32;

/// Most executions one continuation chain admits, including its first page.
///
/// The budget is shared by every handle of the chain: reusing a handle or
/// redeeming handles concurrently draws on it too, so this bounds the total
/// work of a chain, not only its depth. Once it is spent, no new handle is
/// issued and every retained handle of the chain is a stale selection.
pub const AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES: u16 = 256;

/// Response version of client-deferred discovery, whose contract broker
/// version 3 leaves unchanged.
pub const AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION: u16 = 2;

/// Largest page of one `browse` call, and its default.
pub const AI_CAPABILITY_BROWSE_PAGE_MAXIMUM: u16 = 32;

/// Most policy decisions discover or browse sends to
/// [`AiCapabilityAuthorityPolicy::authorize_discovery`](super::AiCapabilityAuthorityPolicy::authorize_discovery) in one call.
/// A host's [`AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`](super::AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations)
/// lowers it. An entity with more grouped roots is decided alone, split
/// across calls, and admitted only once every part is decided.
pub const AI_CAPABILITY_BROWSE_POLICY_BATCH: usize = 256;

/// Largest `browse` offset: the most entries an index set can hold, so every
/// `nextOffset` a browse returns is an accepted offset.
pub const AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET: u32 = 1_048_576;

/// Maximum reviewed static tools one run may reach through the fixed broker.
///
/// Brokered static tools are not provider definitions, so this bound is
/// independent of the 128 exact static bootstrap fingerprints a retained
/// provider session admits.
pub const AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS: usize = 8_192;
