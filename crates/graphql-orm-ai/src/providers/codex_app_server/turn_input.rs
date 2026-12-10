//! Bounded turn input, validation, request conversion, dispatch wrappers, and
//! one-use entity-reference delivery for Codex app-server turns.

mod conversion;
mod dispatch;
mod reference_delivery;
mod types;
mod validation;

pub use dispatch::AiCodexAppServerDispatchTurn;
pub use types::{AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig};

pub(super) use reference_delivery::CodexReferenceDelivery;
