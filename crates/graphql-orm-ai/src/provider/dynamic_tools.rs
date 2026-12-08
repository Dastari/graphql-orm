use async_trait::async_trait;

use crate::AiError;

#[cfg(all(test, any(feature = "sqlite", feature = "provider-codex-app-server")))]
use super::ModelToolDefinition;
#[cfg(any(
    all(test, feature = "sqlite"),
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp"
))]
use super::ModelToolOffer;
use super::{ProviderError, valid_provider_reference};

/// One exact provider-originated application-tool request awaiting a
/// coordinator-owned response.
///
/// Construction is crate-owned. A provider adapter may create this value only
/// after matching the provider-facing name to one exact tool definition in the
/// current validated [`ModelRequest`]. The value is a request, not execution,
/// resolver, egress, or delegation authority.
///
/// [`ModelRequest`]: super::ModelRequest
#[derive(Clone, PartialEq)]
pub struct ProviderDynamicToolCall {
    response_id: String,
    call_id: String,
    tool_id: String,
    provider_name: String,
    tool_fingerprint: String,
    arguments: serde_json::Value,
}

impl std::fmt::Debug for ProviderDynamicToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderDynamicToolCall")
            .field("response_id", &self.response_id)
            .field("call_id", &self.call_id)
            .field("tool_id", &self.tool_id)
            .field("provider_name", &self.provider_name)
            .field("tool_fingerprint", &self.tool_fingerprint)
            .field("arguments", &"<provider-content>")
            .finish()
    }
}

impl ProviderDynamicToolCall {
    #[cfg(any(
        all(test, feature = "sqlite"),
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp"
    ))]
    pub(crate) fn from_offer(
        response_id: impl Into<String>,
        call_id: impl Into<String>,
        offer: &ModelToolOffer,
        arguments: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        let definition = offer.definition();
        let call = Self {
            response_id: response_id.into(),
            call_id: call_id.into(),
            tool_id: definition.tool_id.clone(),
            provider_name: definition.provider_name.clone(),
            tool_fingerprint: definition.fingerprint.clone(),
            arguments,
        };
        if !valid_provider_reference(&call.response_id)
            || !valid_provider_reference(&call.call_id)
            || !call.arguments.is_object()
            || serde_json::to_vec(&call.arguments)
                .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024)
        {
            return Err(ProviderError::Rejected);
        }
        let validator = offer.validator()?;
        if !validator.is_valid(&call.arguments) {
            return Err(ProviderError::Rejected);
        }
        Ok(call)
    }

    #[cfg(all(test, any(feature = "sqlite", feature = "provider-codex-app-server")))]
    pub(crate) fn from_definition(
        response_id: impl Into<String>,
        call_id: impl Into<String>,
        definition: &ModelToolDefinition,
        arguments: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        definition.validate()?;
        Self::from_offer(
            response_id,
            call_id,
            &ModelToolOffer::new(definition.clone()),
            arguments,
        )
    }

    /// Opaque provider response or turn identifier containing this call.
    pub fn response_id(&self) -> &str {
        &self.response_id
    }

    /// Opaque provider call identifier.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Stable registered tool identifier.
    pub fn tool_id(&self) -> &str {
        &self.tool_id
    }

    /// Exact provider-facing name offered in this request.
    pub fn provider_name(&self) -> &str {
        &self.provider_name
    }

    /// Exact registered descriptor fingerprint offered in this request.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Complete schema-validated provider arguments.
    pub fn arguments(&self) -> &serde_json::Value {
        &self.arguments
    }
}

/// A bounded request for an offered tool whose arguments failed its JSON schema.
///
/// This type grants no execution authority and cannot be converted to a
/// [`ProviderDynamicToolCall`]. The coordinator may persist a safe failure so
/// the model can correct its request without restarting the provider turn.
#[derive(Clone, PartialEq)]
pub struct ProviderInvalidDynamicToolCall {
    response_id: String,
    call_id: String,
    tool_id: String,
    provider_name: String,
    tool_fingerprint: String,
    arguments: serde_json::Value,
}

impl std::fmt::Debug for ProviderInvalidDynamicToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderInvalidDynamicToolCall")
            .field("call_id", &self.call_id)
            .field("tool_id", &self.tool_id)
            .field("arguments", &"<rejected-provider-content>")
            .finish()
    }
}

impl ProviderInvalidDynamicToolCall {
    #[cfg(any(
        all(test, feature = "sqlite"),
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp"
    ))]
    pub(crate) fn from_offer(
        response_id: impl Into<String>,
        call_id: impl Into<String>,
        offer: &ModelToolOffer,
        arguments: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        let definition = offer.definition();
        let response_id = response_id.into();
        let call_id = call_id.into();
        if !valid_provider_reference(&response_id)
            || !valid_provider_reference(&call_id)
            || serde_json::to_vec(&arguments).map_or(true, |v| v.len() > 16 * 1024 * 1024)
        {
            return Err(ProviderError::Rejected);
        }
        let validator = offer.validator()?;
        if arguments.is_object() && validator.is_valid(&arguments) {
            return Err(ProviderError::Rejected);
        }
        Ok(Self {
            response_id,
            call_id,
            tool_id: definition.tool_id.clone(),
            provider_name: definition.provider_name.clone(),
            tool_fingerprint: definition.fingerprint.clone(),
            arguments,
        })
    }

    #[cfg(all(test, any(feature = "sqlite", feature = "provider-codex-app-server")))]
    pub(crate) fn from_definition(
        response_id: impl Into<String>,
        call_id: impl Into<String>,
        definition: &ModelToolDefinition,
        arguments: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        definition.validate()?;
        Self::from_offer(
            response_id,
            call_id,
            &ModelToolOffer::new(definition.clone()),
            arguments,
        )
    }

    /// Exact active provider response or turn identifier.
    pub fn response_id(&self) -> &str {
        &self.response_id
    }
    /// Exact provider callback identifier.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }
    /// Stable offered tool identifier, not permission to execute it.
    pub fn tool_id(&self) -> &str {
        &self.tool_id
    }
    /// Exact offered provider-facing alias.
    pub fn provider_name(&self) -> &str {
        &self.provider_name
    }
    /// Fingerprint of the exact offered definition.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }
    /// Rejected untrusted arguments, for protected history only. Never execute them.
    pub fn rejected_arguments(&self) -> &serde_json::Value {
        &self.arguments
    }
}

/// Disclosure-approved response to one exact dynamic application-tool call.
///
/// Fields are private so an adapter cannot swap the call/tool identity after
/// the coordinator has persisted and authorized the result.
#[derive(Clone, PartialEq)]
pub struct ProviderDynamicToolResult {
    call_id: String,
    tool_id: String,
    output: serde_json::Value,
    images: Vec<crate::AiResolvedToolImage>,
    requires_source_delivery: bool,
}

impl std::fmt::Debug for ProviderDynamicToolResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderDynamicToolResult")
            .field("call_id", &self.call_id)
            .field("tool_id", &self.tool_id)
            .field("output", &"<protected>")
            .finish()
    }
}

impl ProviderDynamicToolResult {
    #[cfg(feature = "provider-codex-app-server")]
    pub(crate) fn readiness_probe(call_id: String, tool_id: String) -> Self {
        Self {
            call_id,
            tool_id,
            output: serde_json::json!({"ready": true}),
            images: Vec::new(),
            requires_source_delivery: false,
        }
    }

    #[cfg(all(
        test,
        any(feature = "provider-codex-app-server", feature = "provider-grok-acp")
    ))]
    pub(crate) fn new(
        call: &ProviderDynamicToolCall,
        output: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        if serde_json::to_vec(&output).map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024) {
            return Err(ProviderError::Rejected);
        }
        Ok(Self {
            call_id: call.call_id.clone(),
            tool_id: call.tool_id.clone(),
            output,
            images: Vec::new(),
            requires_source_delivery: false,
        })
    }

    pub(crate) fn persisted(
        call_id: String,
        tool_id: String,
        output: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        if !valid_provider_reference(&call_id)
            || serde_json::to_vec(&output).map_or(true, |v| v.len() > 16 * 1024 * 1024)
        {
            return Err(ProviderError::Rejected);
        }
        Ok(Self {
            call_id,
            tool_id,
            output,
            images: Vec::new(),
            requires_source_delivery: false,
        })
    }

    /// Opaque provider call identifier.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Stable registered tool identifier.
    pub fn tool_id(&self) -> &str {
        &self.tool_id
    }

    /// Separately egress-authorized model-visible result.
    pub fn output(&self) -> &serde_json::Value {
        &self.output
    }

    /// Actual currently authorized typed image content for this exact call. Output reference JSON
    /// alone supplies no image. Adapters must use real image parts, never serialize these bytes
    /// into the result text or fetch a source URL/path.
    pub fn images(&self) -> &[crate::AiResolvedToolImage] {
        &self.images
    }

    pub(crate) fn require_source_delivery(mut self, required: bool) -> Self {
        self.requires_source_delivery = required;
        self
    }

    pub(crate) fn with_images(
        mut self,
        images: Vec<crate::AiResolvedToolImage>,
    ) -> Result<Self, ProviderError> {
        if images.len() > 4
            || images
                .iter()
                .map(crate::AiResolvedToolImage::byte_count)
                .sum::<u64>()
                > 16 * 1024 * 1024
        {
            return Err(ProviderError::Rejected);
        }
        self.images = images;
        Ok(self)
    }
}

/// Current closed application-tool failure envelope version.
pub const AI_APPLICATION_TOOL_FAILURE_VERSION: u16 = 1;

/// Bounded model-visible reason a read tool did not produce a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AiApplicationToolFailureCode {
    /// Trusted exact-attempt refusal with no admitted application execution.
    /// `retryable` is always false: explain the blocker or obtain the required
    /// action; never blindly repeat or bypass approval with a new key.
    NotStarted(crate::ToolPreExecutionRejectionReason),
    /// The model-authored arguments violated the advertised schema.
    InvalidArguments,
    /// The requested public selection exceeds the bounded projection surface.
    SelectionTooLarge,
    /// A selected relationship path exceeds the configured depth.
    RelationshipDepthExceeded,
    /// The complete selected result exceeds its byte or aggregate record budget.
    ResultBudgetExceeded,
    /// The loaded schema/catalogue/target/capability binding is stale: the
    /// published contract changed after the capability was discovered or
    /// described. Discover and describe again before retrying.
    CapabilityStale,
    /// The broker selection is not held by this run: the candidate was never
    /// returned to it, or the `loadedReference` is unknown or expired. This
    /// says nothing about whether the capability exists. Discover or describe
    /// again before retrying.
    SelectionStale,
    /// Current authorization denied the call without disclosing why.
    AuthorizationDenied,
    /// Current authentication or assurance must be renewed before dispatch.
    /// This does not attest absence of earlier application/idempotency work.
    AuthenticationRequired,
    /// Current policy refused this native callback before executor admission.
    /// This does not attest absence of earlier application/idempotency work.
    PreflightAuthorizationDenied,
    /// The target or runtime was temporarily unavailable.
    TemporarilyUnavailable,
    /// The registered tool cannot be executed; the detailed cause is operator-only.
    ToolUnavailable,
    /// A resolver reported a bounded validation failure safe for correction.
    ResolverValidationFailed,
    /// Execution failed without a retained public reason. This proves neither
    /// invalid arguments nor a missing result, and does not permit blind retry.
    ResolverExecutionFailed,
    /// No result exists and current disclosure policy permits that distinction.
    NotFound,
    /// No further tools may execute in this turn; summarize available evidence.
    ToolCallLimitReached,
}

impl AiApplicationToolFailureCode {
    /// Stable machine code written into the failure envelope.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotStarted(reason) => reason.failure_code(),
            Self::InvalidArguments => "invalid_arguments",
            Self::SelectionTooLarge => "selection_too_large",
            Self::RelationshipDepthExceeded => "relationship_depth_exceeded",
            Self::ResultBudgetExceeded => "result_budget_exceeded",
            Self::ToolCallLimitReached => "tool_call_limit_reached",
            Self::CapabilityStale => "capability_stale",
            Self::SelectionStale => "selection_stale",
            Self::AuthorizationDenied => "authorization_denied",
            Self::AuthenticationRequired => "preflight_authentication_required",
            Self::PreflightAuthorizationDenied => "preflight_authorization_denied",
            Self::TemporarilyUnavailable => "temporarily_unavailable",
            Self::ToolUnavailable => "tool_unavailable",
            Self::ResolverValidationFailed => "resolver_validation_failed",
            Self::ResolverExecutionFailed => "resolver_execution_failed",
            Self::NotFound => "not_found",
        }
    }

    /// Whether the model may retry the same tool later in this turn.
    pub const fn retryable(self) -> bool {
        matches!(
            self,
            Self::TemporarilyUnavailable
                | Self::InvalidArguments
                | Self::SelectionTooLarge
                | Self::RelationshipDepthExceeded
                | Self::ResultBudgetExceeded
                | Self::CapabilityStale
                | Self::SelectionStale
                | Self::ResolverValidationFailed
        )
    }
}

/// Content-free model-visible failure for one correlated dynamic-tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApplicationToolFailureEnvelope {
    code: AiApplicationToolFailureCode,
}

impl AiApplicationToolFailureEnvelope {
    /// Creates one closed failure envelope.
    pub const fn new(code: AiApplicationToolFailureCode) -> Self {
        Self { code }
    }

    /// Closed failure code.
    pub const fn code(self) -> AiApplicationToolFailureCode {
        self.code
    }

    /// Serializes the versioned, content-free envelope.
    pub fn to_json(self) -> serde_json::Value {
        serde_json::json!({
            "version": AI_APPLICATION_TOOL_FAILURE_VERSION,
            "ok": false,
            "code": self.code.as_str(),
            "retryable": self.code.retryable(),
        })
    }
}

/// Classifies a library error that can safely become a model-visible tool
/// result. Ambiguous or consequential failures remain `None`.
pub fn classify_safe_application_tool_error(
    error: &AiError,
) -> Option<AiApplicationToolFailureCode> {
    match error {
        AiError::ToolRejectedBeforeExecution(proof) => {
            Some(AiApplicationToolFailureCode::NotStarted(proof.reason()))
        }
        AiError::InvalidInput(message) if message.contains("relationship depth") => {
            Some(AiApplicationToolFailureCode::RelationshipDepthExceeded)
        }
        AiError::InvalidInput(message)
            if message.contains("result-record")
                || message.contains("result record")
                || message.contains("record budget") =>
        {
            Some(AiApplicationToolFailureCode::ResultBudgetExceeded)
        }
        AiError::InvalidInput(message)
            if message.contains("selection is too large")
                || message.contains("selection exceeds")
                || message.contains("complexity limits") =>
        {
            Some(AiApplicationToolFailureCode::SelectionTooLarge)
        }
        AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_SELECTION_STALE => {
            Some(AiApplicationToolFailureCode::SelectionStale)
        }
        AiError::InvalidInput(message) if message.contains("stale") => {
            Some(AiApplicationToolFailureCode::CapabilityStale)
        }
        AiError::InvalidInput(_) => Some(AiApplicationToolFailureCode::InvalidArguments),
        AiError::ResultBudgetExceeded => Some(AiApplicationToolFailureCode::ResultBudgetExceeded),
        AiError::Forbidden => Some(AiApplicationToolFailureCode::AuthorizationDenied),
        AiError::InvalidConfiguration(_) => Some(AiApplicationToolFailureCode::ToolUnavailable),
        AiError::NotFound => Some(AiApplicationToolFailureCode::NotFound),
        AiError::ToolExecutionFailed => Some(AiApplicationToolFailureCode::ResolverExecutionFailed),
        AiError::RuntimeNotReady => Some(AiApplicationToolFailureCode::TemporarilyUnavailable),
        _ => None,
    }
}

/// Typed in-flight bridge for an experimental provider-native application
/// tool request.
///
/// Implementations belong to the coordinator boundary. They must recheck the
/// exact run fence, cancellation, current principal, current rules, registered
/// descriptor, resolver authorization, result disclosure, and result egress
/// before returning. A provider adapter must never implement this trait using
/// direct GraphQL, database, shell, MCP, URL, or credential access.
#[async_trait]
pub trait ProviderDynamicToolResponder: Send + Sync {
    /// Executes and persists one exact request through the coordinator.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when the request is denied,
    /// cancelled, stale, ambiguous, or cannot be returned safely.
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError>;

    /// Revalidates the exact retained result immediately before adapter transport. Adapters must
    /// await this after callback completion and before encoding/sending protected image content.
    /// The compatibility default admits ordinary text only; images require the owning coordinator.
    /// This never executes a tool, renews retention or allocates another effect reservation.
    ///
    /// # Errors
    /// Returns a safe error for revoked/cancelled/stale disclosure or unavailable source evidence.
    async fn authorize_delivery(
        &self,
        result: &ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        if result.images().is_empty() && !result.requires_source_delivery {
            Ok(())
        } else {
            Err(ProviderError::Rejected)
        }
    }

    /// Persists a schema-invalid request without executing its tool.
    ///
    /// The returned correction envelope must pass current authorization,
    /// cancellation, budget, audit and egress checks. The default denies it.
    ///
    /// # Errors
    /// Returns a safe error when durable rejection is unavailable or uncertain.
    async fn reject_invalid_arguments(
        &self,
        _call: ProviderInvalidDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        Err(ProviderError::Rejected)
    }
}
