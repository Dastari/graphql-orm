use serde_json::json;

use super::super::constants::{MAXIMUM_VERSION_BYTES, valid_identifier, valid_version};
use super::super::protocol_wire::{ClientMethod, initialization_capabilities};
use super::AiCodexAppServerProtocolActor;
use crate::ProviderError;

impl AiCodexAppServerProtocolActor {
    /// Encodes the one allowed stable protocol-initialization request.
    ///
    /// The actor always suppresses the exact thread-status, thread-settings,
    /// MCP-startup, and account-rate-limit notifications that this closed
    /// adapter does not consume. The host cannot alter that profile
    /// or suppress authoritative thread, turn, item, usage, dynamic-tool, or
    /// completion traffic.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid client identity, ID
    /// exhaustion, or frame-size overflow.
    pub fn initialize(
        &mut self,
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_identifier(client_name)
            || client_title.trim().is_empty()
            || client_title.len() > MAXIMUM_VERSION_BYTES
            || !valid_version(client_version)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server client identity".to_owned(),
            ));
        }
        self.request(
            ClientMethod::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "title": client_title,
                    "version": client_version,
                },
                "capabilities": initialization_capabilities(false),
            }),
        )
    }

    /// Encodes initialization with the experimental API capability required
    /// by app-server dynamic tools and the same closed notification profile.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive error for invalid client identity, ID
    /// exhaustion, or frame-size overflow.
    pub fn initialize_with_dynamic_tools(
        &mut self,
        client_name: &str,
        client_title: &str,
        client_version: &str,
    ) -> Result<Vec<u8>, ProviderError> {
        if !valid_identifier(client_name)
            || client_title.trim().is_empty()
            || client_title.len() > MAXIMUM_VERSION_BYTES
            || !valid_version(client_version)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Codex app-server client identity".to_owned(),
            ));
        }
        self.request(
            ClientMethod::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "title": client_title,
                    "version": client_version,
                },
                "capabilities": initialization_capabilities(true),
            }),
        )
    }

    /// Encodes the one allowed post-initialization notification.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when the configured frame
    /// ceiling cannot contain the notification.
    pub fn initialized(&self) -> Result<Vec<u8>, ProviderError> {
        self.encode(json!({"method": "initialized", "params": {}}))
    }
}
