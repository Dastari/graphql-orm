//! OpenAI Responses API background submission, bounded retrieval, and
//! observation normalization.

mod normalize;
mod output;
mod retrieve;
mod submit;

pub(super) use normalize::normalize_background_response;
