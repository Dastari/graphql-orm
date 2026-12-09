//! OpenAI Responses API SSE event normalization, citation provenance
//! validation, and wire-level bounds enforcement.

mod dispatch;
mod helpers;
mod items;
mod lifecycle;
mod types;

#[cfg(all(test, feature = "provider-openai-core"))]
pub(super) use helpers::openai_stream_error;
#[cfg(feature = "provider-openai-core")]
pub(super) use helpers::{
    normalize_openai_citation, optional_nested_u64, valid_responses_reference,
};
pub(super) use types::{OpenAiEventNormalizer, OpenAiToolBinding};
