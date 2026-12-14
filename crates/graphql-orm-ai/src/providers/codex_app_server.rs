//! Strict run-scoped Codex app-server process and retained-thread boundary.
//!
//! The default path reuses one bounded process while starting a fresh ephemeral
//! thread per call. A separately planned provider-session path may resume one
//! exact protected thread cursor. Experimental dynamic tools are disabled by
//! default; when a registration explicitly enables them, the adapter admits
//! only exact reviewed definitions and delegates execution back to the
//! ordinary coordinator. Every other server-initiated request remains
//! forbidden.

mod constants;
mod dynamic_tool_counter;
mod launch_profile;
mod process;
mod protocol_accept;
mod protocol_actor;
mod protocol_envelopes;
mod protocol_items;
mod protocol_notifications;
mod protocol_threads;
mod protocol_turns;
mod protocol_types;
mod protocol_writer;
mod provider;
mod registration;
mod run_limits;
mod run_pool;
mod run_pool_threads;
mod run_pool_turns;
mod schema_projection;
mod turn_input;
mod validation;
mod web_search;

#[cfg(all(test, feature = "tool-media-image"))]
#[path = "codex_tool_media.rs"]
mod tool_media_tests;

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod tests_cleanup;
#[cfg(test)]
mod tests_item_timing;
#[cfg(test)]
mod tests_live;
#[cfg(test)]
mod tests_native_controls;
#[cfg(test)]
mod tests_protocol_dynamic_tools;
#[cfg(test)]
mod tests_protocol_lifecycle;
#[cfg(test)]
mod tests_protocol_notifications;
#[cfg(test)]
mod tests_protocol_threads;
#[cfg(test)]
mod tests_protocol_writer;
#[cfg(test)]
mod tests_provider;
#[cfg(test)]
mod tests_read_state;
#[cfg(test)]
mod tests_registration;
#[cfg(test)]
mod tests_run_pool;
#[cfg(test)]
mod tests_run_pool_lifecycle;
#[cfg(test)]
mod tests_schema_projection;
#[cfg(test)]
mod tests_tolerance;
#[cfg(test)]
mod tests_version_readiness;
#[cfg(test)]
mod tests_web_search;

// `codex_tool_media.rs` reads these names through `use super::*`.
#[cfg(all(test, feature = "tool-media-image"))]
use base64::Engine as _;
#[cfg(all(test, feature = "tool-media-image"))]
use serde_json::{Value, json};

#[cfg(all(test, feature = "tool-media-image"))]
use crate::ModelInputBlock;

pub use constants::AI_CODEX_APP_SERVER_PROTOCOL_V2;
pub use launch_profile::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerLaunchProfile,
    AiCodexAppServerModelToolMode,
};
pub use process::{
    AiCodexAppServerLaunchedProcess, AiCodexAppServerRunProcess, AiCodexAppServerRunProcessFactory,
};
pub use protocol_actor::AiCodexAppServerProtocolActor;
pub use protocol_types::AiCodexAppServerInbound;
pub use protocol_writer::AiCodexAppServerWriter;
pub use provider::AiCodexAppServerProvider;
pub use registration::AiCodexAppServerRegistration;
pub use run_limits::AiCodexAppServerRunLimits;
pub use run_pool::AiCodexAppServerRunPool;
pub use turn_input::{
    AiCodexAppServerTurnDispatch, AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig,
};
