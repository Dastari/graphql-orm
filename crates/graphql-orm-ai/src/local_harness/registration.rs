use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::harness_text::is_invalid_command_character;
use crate::{ProviderCapabilities, ProviderError};

use super::limits::AiLocalHarnessLimits;
use super::validation::{normal_absolute_path, safe_capabilities, valid_identifier};

const MAXIMUM_ARGUMENTS: usize = 64;
const MAXIMUM_ARGUMENT_BYTES: usize = 8 * 1024;
const MAXIMUM_VERSION_BYTES: usize = 200;

/// Immutable deployment registration for one installed harness model.
///
/// Registrations are ordinary host configuration, never GraphQL input or model
/// output. This type deliberately has no environment, shell, mount, credential,
/// or network field. A launcher must execute the absolute path directly with
/// the fixed arguments, clear the inherited environment, deny network, verify
/// the executable digest without a time-of-check/time-of-use gap, apply the
/// named sandbox profile and resource limits, and contain the complete process
/// tree. Constructing this value proves only syntactic registration validity.
#[derive(Clone)]
pub struct AiLocalHarnessRegistration {
    logical_model: String,
    executable: PathBuf,
    arguments: Arc<[String]>,
    working_directory: PathBuf,
    executable_sha256: String,
    executable_version: String,
    sandbox_profile: String,
    limits: AiLocalHarnessLimits,
    capabilities: ProviderCapabilities,
    resolved_entity_reference_delivery: Option<Duration>,
}

impl std::fmt::Debug for AiLocalHarnessRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiLocalHarnessRegistration")
            .field("logical_model", &self.logical_model)
            .field("executable", &"<deployment-registered>")
            .field("arguments", &"<deployment-registered>")
            .field("working_directory", &"<sandboxed>")
            .field("executable_sha256", &"<verified-digest>")
            .field("executable_version", &"<deployment-reviewed>")
            .field("sandbox_profile", &"<deployment-reviewed>")
            .field("limits", &self.limits)
            .field("capabilities", &self.capabilities)
            .field(
                "resolved_entity_reference_delivery",
                &self.resolved_entity_reference_delivery,
            )
            .finish()
    }
}

impl AiLocalHarnessRegistration {
    /// Creates one immutable deployment-owned registration.
    ///
    /// The safe protocol supports streaming text, optional structured output,
    /// and an optional exact stateless application-tool contract. File/image
    /// input, built-in tools, provider-retained continuation, background work,
    /// embeddings, and coding authority must be false in `capabilities`.
    /// `custom_tools` and `stateless_continuation` must be enabled together;
    /// `parallel_tool_calls` may be enabled only with that pair.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for malformed IDs,
    /// relative or non-normal paths, missing digest, sandbox or version,
    /// excessive arguments, invalid limits, or unsupported capabilities.
    /// Paths, arguments, and the executable version also reject control and
    /// Unicode format characters and Unicode line and paragraph separators.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        logical_model: impl Into<String>,
        executable: impl Into<PathBuf>,
        arguments: Vec<String>,
        working_directory: impl Into<PathBuf>,
        executable_sha256: impl Into<String>,
        executable_version: impl Into<String>,
        sandbox_profile: impl Into<String>,
        limits: AiLocalHarnessLimits,
        capabilities: ProviderCapabilities,
    ) -> Result<Self, ProviderError> {
        let registration = Self {
            logical_model: logical_model.into(),
            executable: executable.into(),
            arguments: arguments.into(),
            working_directory: working_directory.into(),
            executable_sha256: executable_sha256.into(),
            executable_version: executable_version.into(),
            sandbox_profile: sandbox_profile.into(),
            limits,
            capabilities,
            resolved_entity_reference_delivery: None,
        };
        registration.validate()?;
        Ok(registration)
    }

    /// Opts this registration in to receiving what entity references
    /// resolved to. Off by default: without this call the harness process is
    /// sent the unavailable marker for every reference, whatever the
    /// deployment's [`crate::AiEntityReferenceRegistry`] resolves.
    ///
    /// `maximum_age` bounds the time from the start of resolution to the
    /// moment the one stdin write that carries the data may begin. It covers
    /// the host hook, process launch and frame encoding. A request whose
    /// resolution is older than that when its write would start is written
    /// with markers instead. A write that has started may complete; one
    /// still in progress when the bound passes is stopped, the turn fails
    /// and the process is killed without a graceful close, so no remainder
    /// of the frame is delivered.
    ///
    /// Opting in is a disclosure decision the crate cannot check. Reference
    /// data written to the process is outside the crate from then on: the
    /// host must make sure the harness, its sandbox and any log or transcript
    /// it keeps may hold that data and are cleaned up under the host's
    /// retention rules.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds
    /// [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        if maximum_age.is_zero() || maximum_age > crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
            return Err(ProviderError::InvalidConfiguration(
                "invalid entity-reference delivery age".to_owned(),
            ));
        }
        self.resolved_entity_reference_delivery = Some(maximum_age);
        Ok(self)
    }

    /// The freshness bound of resolved entity-reference delivery, or `None`
    /// when the registration has not opted in and receives markers only.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        self.limits.validate()?;
        if !normal_absolute_path(&self.executable) {
            return Err(ProviderError::InvalidConfiguration(
                "invalid local-harness executable".to_owned(),
            ));
        }
        if !normal_absolute_path(&self.working_directory) {
            return Err(ProviderError::InvalidConfiguration(
                "invalid local-harness working_directory".to_owned(),
            ));
        }
        if self.arguments.len() > MAXIMUM_ARGUMENTS
            || self.arguments.iter().any(|argument| {
                argument.is_empty()
                    || argument.len() > MAXIMUM_ARGUMENT_BYTES
                    || argument.chars().any(is_invalid_command_character)
            })
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid local-harness arguments".to_owned(),
            ));
        }
        if self.executable_version.is_empty()
            || self.executable_version.len() > MAXIMUM_VERSION_BYTES
            || self
                .executable_version
                .chars()
                .any(is_invalid_command_character)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid local-harness executable_version".to_owned(),
            ));
        }
        if !valid_identifier(&self.logical_model)
            || !crate::valid_sha256(&self.executable_sha256)
            || !valid_identifier(&self.sandbox_profile)
            || !safe_capabilities(&self.capabilities)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid local-harness registration".to_owned(),
            ));
        }
        Ok(())
    }

    /// Logical model selected by a server-authored route.
    pub fn logical_model(&self) -> &str {
        &self.logical_model
    }

    /// Absolute executable path supplied only to the trusted launcher.
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// Fixed argument vector supplied only to the trusted launcher.
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }

    /// Absolute sandbox working directory supplied only to the trusted
    /// launcher. This is not an application workspace grant.
    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    /// Required lowercase SHA-256 of the executable image.
    pub fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    /// Deployment-reviewed executable/protocol version.
    pub fn executable_version(&self) -> &str {
        &self.executable_version
    }

    /// Deployment-owned operating-system/container sandbox profile.
    pub fn sandbox_profile(&self) -> &str {
        &self.sandbox_profile
    }

    /// Required process and protocol ceilings.
    pub const fn limits(&self) -> AiLocalHarnessLimits {
        self.limits
    }

    /// Capabilities reviewed for this exact registration.
    pub fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }
}
