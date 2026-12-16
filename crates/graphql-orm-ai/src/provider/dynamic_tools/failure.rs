use crate::AiError;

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
        AiError::RuntimeNotReady | AiError::ToolAuthorityUnavailable => {
            Some(AiApplicationToolFailureCode::TemporarilyUnavailable)
        }
        _ => None,
    }
}
