//! Per-message structured entity references.
//!
//! A sender may attach a bounded list of `{kind, id}` references to one
//! message. A reference is a request to look something up, never authority.
//! Only the handle is stored. Whatever a reference resolves to is produced by
//! the host, for the principal that is current at the moment of use, every
//! time the reference is used: when a client reads the transcript and when a
//! provider request is dispatched. Nothing a past principal could read is kept.
//!
//! Everything that can be cloned, stored, logged or retried ([`ModelRequest`],
//! plans, continuations, checkpoints, call results) carries handles only.
//! What a reference resolves to exists in one place: a
//! [`ModelDispatchRequest`], which is neither `Clone` nor `Serialize`, prints
//! nothing resolved through `Debug`, is built by the provider-call executor
//! immediately before a request is sent, and is dropped when the call ends.

mod delivery;
mod dispatch;
mod envelopes;
mod registry;
#[cfg(test)]
mod tests;
mod types;

#[cfg(doc)]
use crate::ModelRequest;

pub use delivery::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE;
#[cfg(all(
    test,
    any(
        feature = "local-harness",
        feature = "provider-grok-acp",
        feature = "provider-claude-code",
        feature = "provider-antigravity-acp",
        feature = "provider-codex-app-server",
        feature = "provider-openai-core",
        feature = "provider-anthropic-core",
        feature = "provider-xai-core",
        feature = "provider-ollama-core",
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    )
))]
pub(crate) use delivery::DELAY_BEFORE_RESOLVED_WRITE;
#[cfg(any(
    feature = "local-harness",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "provider-codex-app-server"
))]
pub(crate) use delivery::{ResolvedWrite, write_resolved_before};
pub use dispatch::{ModelDispatchReferences, ModelDispatchRequest};
#[cfg(feature = "provider-codex-app-server")]
pub(crate) use envelopes::{entity_reference_unavailable_marker, is_entity_reference_envelope};
pub use envelopes::{is_entity_reference_block_kind, withhold_request_entity_references};
pub(crate) use envelopes::{
    redact_model_blocks, redact_model_continuation, reserved_egress_bytes, stored_handle,
    stored_handle_content, unreserved_handle_block, user_message_text_block,
};
pub use registry::{AiEntityReferenceLimits, AiEntityReferenceRegistry};
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use types::AiEntityReferenceOutcome;
pub use types::{
    AI_ENTITY_REFERENCE_BLOCK_KIND, AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES,
    AI_ENTITY_REFERENCE_MODEL_BLOCK_TYPE, AI_ENTITY_REFERENCE_PROVENANCE, AiEntityReferenceInput,
    AiEntityReferenceNotice, AiEntityReferenceNoticeCode, AiEntityReferenceResolver,
    AiEntityReferenceUse, AiMessageEntityReferenceInput, AiResolvedEntityReference,
};
pub(crate) use types::{MAXIMUM_ENTITY_REFERENCES, MAXIMUM_USER_MESSAGE_BLOCKS};
