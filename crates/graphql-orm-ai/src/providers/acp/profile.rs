//! Sealed internal ACP harness profile trait and standard lifecycle helpers.

use serde_json::{Value, json};

use super::framing::{AcpWireCounters, rejected, send_json_frame};
use super::transport::AcpWireTransport;
use crate::ProviderError;

pub(in crate::providers) mod sealed {
    pub(in crate::providers) trait Sealed {}
}

/// Sealed harness-specific ACP protocol profile.
///
/// Profiles declare reviewed protocol versions, required capabilities,
/// authentication expectations, session setup parameters, and session-close
/// support behind typed Rust hooks — never configurable arbitrary methods or
/// untyped JSON overrides.
pub(in crate::providers) trait AcpHarnessProfile:
    sealed::Sealed + Send + Sync
{
    /// Reviewed ACP protocol versions accepted by this profile (no optimistic
    /// downgrade outside this exact matrix).
    fn supported_protocol_versions(&self) -> &'static [u64];

    /// Client name reported in `initialize.clientInfo.name`.
    fn client_name(&self) -> &'static str {
        "graphql-orm-ai"
    }

    /// Client version reported in `initialize.clientInfo.version`.
    fn client_version(&self) -> &'static str {
        "1"
    }

    /// Minimal client capabilities disabling client filesystem and terminal
    /// access (`BrokerOnly`).
    fn client_capabilities(&self) -> Value {
        json!({
            "fs": {
                "readTextFile": false,
                "writeTextFile": false
            },
            "terminal": false
        })
    }

    /// Validates the peer's `initialize` response against this profile's exact
    /// protocol matrix, authentication method requirement, and isolation
    /// attestation.
    fn validate_initialize(&self, response: &Value) -> Result<(), ProviderError>;

    /// Parameters for the `authenticate` RPC after `initialize`.
    fn authenticate_params(&self) -> Value;

    /// Validates the peer's `authenticate` response.
    fn validate_authenticate(&self, response: &Value) -> Result<(), ProviderError>;

    /// Parameters for `session/new` in an empty private working directory.
    fn session_new_params(&self, cwd: &str) -> Value;

    /// Validates `session/new` response (model, isolation, and session ID)
    /// before any user prompt content may be disclosed.
    fn validate_session_new(&self, response: &Value) -> Result<String, ProviderError>;
}

/// Sends a standard `session/cancel` notification for `session_id`.
pub(in crate::providers) async fn send_session_cancel(
    transport: &dyn AcpWireTransport,
    session_id: &str,
) -> Result<(), ProviderError> {
    if session_id.is_empty() {
        return Err(rejected());
    }
    send_json_frame(
        transport,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": session_id }
        }),
    )
    .await
}

/// Sends a standard `initialize` request for `profile` using the next RPC ID.
pub(in crate::providers) async fn send_initialize_request<P: AcpHarnessProfile>(
    profile: &P,
    counters: &mut AcpWireCounters,
    transport: &dyn AcpWireTransport,
) -> Result<u64, ProviderError> {
    let protocol_version = *profile
        .supported_protocol_versions()
        .first()
        .ok_or(ProviderError::Unsupported)?;
    let id = counters.next_id()?;
    send_json_frame(
        transport,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "initialize",
            "params": {
                "protocolVersion": protocol_version,
                "clientCapabilities": profile.client_capabilities(),
                "clientInfo": {
                    "name": profile.client_name(),
                    "version": profile.client_version()
                }
            }
        }),
    )
    .await?;
    Ok(id)
}
