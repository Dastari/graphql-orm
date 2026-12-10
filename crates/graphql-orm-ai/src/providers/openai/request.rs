//! OpenAI Responses API request-body mapping, stateless conversation replay,
//! and built-in tool wire projections.

mod body;
mod builtins;
mod input;
mod replay;
mod tools;

pub(super) use builtins::model_builtin_kind;
