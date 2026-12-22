//! Shared internal ACP stdio JSON-RPC framing, strict duplicate-key JSON
//! parsing, one-way resolved-write fence, and sealed harness profile contract.
//!
//! Compiled only when at least one ACP provider feature (`provider-grok-acp`
//! or `provider-antigravity-acp`) is enabled. Never exposes a public transport
//! injection seam or vendor-specific extensions.

pub(in crate::providers) mod framing;
#[cfg(feature = "provider-antigravity-acp")]
pub(in crate::providers) mod profile;
pub(in crate::providers) mod transport;

#[cfg(any(
    feature = "provider-grok-acp",
    all(test, feature = "provider-antigravity-acp")
))]
pub(in crate::providers) use framing::ACP_MAX_FRAMES;
pub(in crate::providers) use framing::{
    ACP_MAX_FRAME_BYTES, classified, classify_protocol, encode_literal_prompt,
    exact_session_update, rejected,
};
#[cfg(feature = "provider-grok-acp")]
pub(in crate::providers) use framing::{ACP_MAX_TOTAL_WIRE_BYTES, has_exact_keys};
#[cfg(feature = "provider-antigravity-acp")]
pub(in crate::providers) use framing::{
    AcpWireCounters, is_valid_acp_id, is_valid_rpc_id, parse_strict_json_slice, send_json_frame,
};
pub(in crate::providers) use transport::{AcpWireTransport, FencedTransport};
