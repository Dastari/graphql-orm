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
mod process;
mod protocol_actor;
mod protocol_inbound;
mod protocol_wire;
mod provider;
mod registration;
mod run_pool;
mod schema_projection;
mod turn_input;
mod web_search;

#[cfg(test)]
use crate::ModelInputBlock;
#[cfg(test)]
use base64::Engine as _;
#[cfg(test)]
use serde_json::{Value, json};

#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod tests_lifecycle_and_pool;
#[cfg(test)]
mod tests_protocol_actor;
#[cfg(test)]
mod tests_protocol_web_search_and_timing;
#[cfg(test)]
mod tests_registration_and_projection;
#[cfg(test)]
mod tests_support;
#[cfg(test)]
mod tests_version_readiness;
#[cfg(test)]
#[path = "codex_tool_media.rs"]
mod tool_media_tests;

pub use constants::AI_CODEX_APP_SERVER_PROTOCOL_V2;
pub use process::{
    AiCodexAppServerLaunchedProcess, AiCodexAppServerRunProcess, AiCodexAppServerRunProcessFactory,
};
pub use protocol_actor::AiCodexAppServerProtocolActor;
pub use protocol_wire::AiCodexAppServerInbound;
pub use provider::AiCodexAppServerProvider;
pub use registration::{
    AiCodexAppServerBootstrapInstructions, AiCodexAppServerLaunchProfile,
    AiCodexAppServerModelToolMode, AiCodexAppServerRegistration, AiCodexAppServerRunLimits,
};
pub use run_pool::AiCodexAppServerRunPool;
pub use turn_input::{
    AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput, AiCodexAppServerWebSearchTurnConfig,
};
