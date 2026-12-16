//! Public error contract.

use async_graphql::ErrorExtensions;
use thiserror::Error;

/// Closed content-free reason an owner retry was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiRetryRefusalReason {
    /// The run is not terminally failed.
    NotFailed,
    /// Safe re-execution is unproven.
    Uncertain,
    /// An answer already exists.
    AlreadyAnswered,
    /// Another disposition already won.
    AlreadyDisposed,
}

impl AiRetryRefusalReason {
    /// Stable GraphQL extension value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFailed => "not_failed",
            Self::Uncertain => "uncertain",
            Self::AlreadyAnswered => "already_answered",
            Self::AlreadyDisposed => "already_disposed",
        }
    }
}

/// Content-free reason a provider endpoint fails validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum AiProviderEndpointPathError {
    /// An origin-based adapter requires a root URL.
    #[error("use a provider origin with a root path")]
    OriginRequired,
    /// An exact-endpoint adapter requires a path other than root.
    #[error("use a provider endpoint with a non-root path of at most 2048 bytes")]
    ExactEndpointRequired,
    /// The stored configurable endpoint is missing, unparseable, or has an unsafe URL shape.
    #[error("stored provider endpoint is missing or malformed")]
    MalformedEndpoint,
}

/// Stable library error.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AiError {
    /// Configuration is invalid.
    #[error("invalid AI configuration: {0}")]
    InvalidConfiguration(String),
    /// Requested item already exists.
    #[error("AI resource already exists: {0}")]
    AlreadyExists(String),
    /// Requested item was not found or is not visible.
    #[error("AI resource not found")]
    NotFound,
    /// Current state changed or an idempotency/CAS precondition failed.
    #[error("AI operation conflicts with current state")]
    Conflict,
    /// Owner retry was refused using only a closed public reason.
    #[error("AI operation conflicts with current state")]
    RetryRefused(AiRetryRefusalReason),
    /// Current principal is not authorized.
    #[error("AI operation forbidden")]
    Forbidden,
    /// A configuration operation requires current host-accepted MFA.
    #[error("additional authentication is required")]
    RecentMfaRequired,
    /// External disclosure was denied.
    #[error("AI data egress denied")]
    EgressDenied,
    /// No applicable atomic budget had enough capacity for the operation.
    #[error("AI budget denied")]
    BudgetDenied,
    /// Provider execution was denied by an atomic budget before dispatch.
    ///
    /// This is an execution-boundary proof, not a generic budget error. It may
    /// be returned only when provider transport was never attempted and no
    /// budget reservation remains held. Budget limits reached during a
    /// provider/tool loop must use [`Self::BudgetDenied`] instead.
    #[error("AI budget denied")]
    PreTransportBudgetDenied,
    /// Provider execution failed before the request crossed its dispatch boundary.
    ///
    /// This is a proof-bearing execution classification, not a generic provider
    /// error. It may be returned only for a local pre-transport failure or after
    /// the adapter reports `RejectedBeforeDispatch`, once the executor proves
    /// no reservation exists or durably releases the unstarted reservation.
    /// A failure after possible dispatch
    /// must use [`Self::ProviderFailed`] and remain recovery-required.
    #[error("AI provider operation failed before dispatch")]
    PreTransportProviderFailed,
    /// Retained protected tool content became unavailable before provider dispatch. The
    /// unstarted reservation was durably released. A coordinator may reset the old cursor and
    /// send only independently reopened current human input with a truthful withholding notice;
    /// this never authorizes replay of the original effects or the unavailable history.
    #[error("retained tool content is unavailable before dispatch")]
    PreTransportToolSourceUnavailable,
    /// Input failed a public schema contract.
    #[error("invalid AI input: {0}")]
    InvalidInput(String),
    /// A saved provider profile would not satisfy the adapter's path contract.
    #[error("invalid AI provider endpoint path: {0}")]
    InvalidProviderEndpointPath(#[from] AiProviderEndpointPathError),
    /// A tool result exceeded its reviewed byte or record budget.
    #[error("AI tool result exceeded its reviewed budget")]
    ResultBudgetExceeded,
    /// Authentication dependency failed closed.
    #[error("AI principal reauthorization failed")]
    ReauthorizationFailed,
    /// Host GraphQL execution failed safely.
    #[error("AI tool execution failed")]
    ToolExecutionFailed,
    /// The authority needed to execute a tool could not be confirmed: the
    /// authority service gave no answer, timed out, or failed transiently.
    ///
    /// Nothing refused the request, so this is never [`Self::Forbidden`]. A
    /// caller may retry later with fresh authority. This variant does not by
    /// itself attest that no effect occurred: a mutation lifecycle that cannot
    /// prove its attempt crossed no effect boundary keeps its recovery fence.
    #[error("AI tool authority is temporarily unavailable")]
    ToolAuthorityUnavailable,
    /// The authenticated bridge validated exact trusted no-effect evidence.
    /// This is not an inference from a generic resolver or transport failure.
    #[error("AI tool was refused before execution")]
    ToolRejectedBeforeExecution(crate::ToolPreExecutionRejection),
    /// Provider operation failed safely.
    #[error("AI provider operation failed")]
    ProviderFailed,
    /// A provider execution ceiling ended the response after possible dispatch.
    /// This explains the failure but proves neither complete usage nor safe replay.
    #[error("AI provider execution limit reached")]
    ProviderExecutionLimit,
    /// The provider did not supply complete authoritative terminal usage.
    #[error("AI provider terminal usage is incomplete")]
    ProviderUsageIncomplete,
    /// The provider supplied terminal usage outside its reviewed contract.
    #[error("AI provider terminal usage is invalid")]
    ProviderUsageInvalid,
    /// A stateless provider turn completed and was metered, but the adapter
    /// refused one provider-native item outside the admitted model surface.
    ///
    /// This is a proof-bearing terminal classification, not a generic parser
    /// error. It may be returned only after authoritative usage was committed,
    /// no assistant answer was admitted, no application or hosted tool effect
    /// crossed the host boundary, and the adapter's deployment contract proves
    /// the refused native item was contained. Retained-session turns and
    /// incomplete streams must use [`Self::ProviderFailed`] instead.
    #[error("AI provider-native item was rejected")]
    StatelessNativeItemRejected,
    /// A legacy session has no proven immutable execution selection.
    #[error("AI session execution selection is unbound")]
    SessionExecutionUnbound,
    /// The exact session selection is unavailable or cannot be safely admitted.
    #[error("AI session execution selection is unavailable")]
    SessionExecutionUnavailable,
    /// Runtime has not passed startup/restore readiness checks.
    #[error("AI runtime is not ready")]
    RuntimeNotReady,
    /// Durable persistence is temporarily unavailable or failed safely.
    #[error("AI persistence operation failed")]
    PersistenceFailed,
    /// A retained provider session is cleaning up or waiting to rebind.
    #[error("AI provider session is temporarily deferred")]
    ProviderSessionDeferred,
}

impl AiError {
    /// Stable public error code.
    pub const fn public_code(&self) -> &'static str {
        match self {
            Self::InvalidConfiguration(_) => "AI_INVALID_CONFIGURATION",
            Self::AlreadyExists(_) => "AI_ALREADY_EXISTS",
            Self::NotFound => "AI_NOT_FOUND",
            Self::Conflict | Self::RetryRefused(_) => "AI_CONFLICT",
            Self::Forbidden => "AI_FORBIDDEN",
            Self::RecentMfaRequired => "AI_RECENT_MFA_REQUIRED",
            Self::EgressDenied => "AI_EGRESS_DENIED",
            Self::BudgetDenied => "AI_BUDGET_DENIED",
            Self::PreTransportBudgetDenied => "AI_BUDGET_DENIED",
            Self::PreTransportProviderFailed => "AI_PROVIDER_FAILED",
            Self::PreTransportToolSourceUnavailable => "AI_TOOL_SOURCE_UNAVAILABLE",
            Self::InvalidInput(_) => "AI_INVALID_INPUT",
            Self::InvalidProviderEndpointPath(_) => "AI_INVALID_PROVIDER_ENDPOINT_PATH",
            Self::ResultBudgetExceeded => "AI_RESULT_BUDGET_EXCEEDED",
            Self::ReauthorizationFailed => "AI_REAUTHORIZATION_FAILED",
            Self::ToolExecutionFailed => "AI_TOOL_EXECUTION_FAILED",
            Self::ToolAuthorityUnavailable => "AI_TOOL_AUTHORITY_UNAVAILABLE",
            Self::ToolRejectedBeforeExecution(_) => "AI_TOOL_NOT_STARTED",
            Self::ProviderFailed => "AI_PROVIDER_FAILED",
            Self::ProviderExecutionLimit => "AI_PROVIDER_EXECUTION_LIMIT",
            Self::ProviderUsageIncomplete => "AI_PROVIDER_USAGE_INCOMPLETE",
            Self::ProviderUsageInvalid => "AI_PROVIDER_USAGE_INVALID",
            Self::StatelessNativeItemRejected => "AI_PROVIDER_FAILED",
            Self::RuntimeNotReady => "AI_RUNTIME_NOT_READY",
            Self::SessionExecutionUnbound => "AI_SESSION_EXECUTION_UNBOUND",
            Self::SessionExecutionUnavailable => "AI_SESSION_EXECUTION_UNAVAILABLE",
            Self::PersistenceFailed => "AI_PERSISTENCE_FAILED",
            Self::ProviderSessionDeferred => "AI_PROVIDER_SESSION_DEFERRED",
        }
    }

    /// Stable, content-free lower-snake-case name of the error variant.
    ///
    /// Unlike [`Self::public_code`], every variant has a distinct value, so a
    /// durable outcome or operator log can record exactly which refusal
    /// occurred (for example `budget_denied` versus
    /// `pre_transport_budget_denied`). The value never includes a variant's
    /// payload text, so it is safe to persist and log. It is a diagnostic
    /// classification only and proves nothing about side effects.
    pub const fn classification(&self) -> &'static str {
        match self {
            Self::InvalidConfiguration(_) => "invalid_configuration",
            Self::AlreadyExists(_) => "already_exists",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::RetryRefused(_) => "retry_refused",
            Self::Forbidden => "forbidden",
            Self::RecentMfaRequired => "recent_mfa_required",
            Self::EgressDenied => "egress_denied",
            Self::BudgetDenied => "budget_denied",
            Self::PreTransportBudgetDenied => "pre_transport_budget_denied",
            Self::PreTransportProviderFailed => "pre_transport_provider_failed",
            Self::PreTransportToolSourceUnavailable => "pre_transport_tool_source_unavailable",
            Self::InvalidInput(_) => "invalid_input",
            Self::InvalidProviderEndpointPath(_) => "invalid_provider_endpoint_path",
            Self::ResultBudgetExceeded => "result_budget_exceeded",
            Self::ReauthorizationFailed => "reauthorization_failed",
            Self::ToolExecutionFailed => "tool_execution_failed",
            Self::ToolAuthorityUnavailable => "tool_authority_unavailable",
            Self::ToolRejectedBeforeExecution(_) => "tool_rejected_before_execution",
            Self::ProviderFailed => "provider_failed",
            Self::ProviderExecutionLimit => "provider_execution_limit",
            Self::ProviderUsageIncomplete => "provider_usage_incomplete",
            Self::ProviderUsageInvalid => "provider_usage_invalid",
            Self::StatelessNativeItemRejected => "stateless_native_item_rejected",
            Self::SessionExecutionUnbound => "session_execution_unbound",
            Self::SessionExecutionUnavailable => "session_execution_unavailable",
            Self::RuntimeNotReady => "runtime_not_ready",
            Self::PersistenceFailed => "persistence_failed",
            Self::ProviderSessionDeferred => "provider_session_deferred",
        }
    }
}

impl ErrorExtensions for AiError {
    fn extend(&self) -> async_graphql::Error {
        async_graphql::Error::new(self.to_string()).extend_with(|_, extensions| {
            extensions.set("code", self.public_code());
            if let Self::RetryRefused(reason) = self {
                extensions.set("retryRefusal", reason.as_str());
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_limit_and_usage_codes_are_distinct_and_content_free() {
        for (error, code) in [
            (
                AiError::ProviderExecutionLimit,
                "AI_PROVIDER_EXECUTION_LIMIT",
            ),
            (
                AiError::ProviderUsageIncomplete,
                "AI_PROVIDER_USAGE_INCOMPLETE",
            ),
            (AiError::ProviderUsageInvalid, "AI_PROVIDER_USAGE_INVALID"),
        ] {
            assert_eq!(error.public_code(), code);
            assert_ne!(error.public_code(), AiError::ProviderFailed.public_code());
        }
    }

    #[test]
    fn stateless_native_item_rejection_keeps_the_provider_failure_public_code() {
        assert_eq!(
            AiError::StatelessNativeItemRejected.public_code(),
            "AI_PROVIDER_FAILED"
        );
    }

    #[test]
    fn pre_transport_provider_failure_keeps_the_provider_failure_public_code() {
        assert_eq!(
            AiError::PreTransportProviderFailed.public_code(),
            "AI_PROVIDER_FAILED"
        );
    }

    #[test]
    fn session_selection_recovery_codes_are_distinct_and_redacted() {
        assert_eq!(
            AiError::SessionExecutionUnbound.public_code(),
            "AI_SESSION_EXECUTION_UNBOUND"
        );
        assert_eq!(
            AiError::SessionExecutionUnavailable.public_code(),
            "AI_SESSION_EXECUTION_UNAVAILABLE"
        );
        assert_ne!(
            AiError::SessionExecutionUnbound.to_string(),
            AiError::SessionExecutionUnavailable.to_string()
        );
    }

    #[test]
    fn result_budget_exceeded_has_a_distinct_public_code() {
        assert_eq!(
            AiError::ResultBudgetExceeded.public_code(),
            "AI_RESULT_BUDGET_EXCEEDED"
        );
    }

    #[test]
    fn tool_authority_unavailable_is_distinct_from_denial_and_generic_failure() {
        let error = AiError::ToolAuthorityUnavailable;
        assert_eq!(error.public_code(), "AI_TOOL_AUTHORITY_UNAVAILABLE");
        assert_eq!(error.classification(), "tool_authority_unavailable");
        for other in [
            AiError::Forbidden,
            AiError::ReauthorizationFailed,
            AiError::ToolExecutionFailed,
        ] {
            assert_ne!(error.public_code(), other.public_code());
            assert_ne!(error.classification(), other.classification());
            assert_ne!(error.to_string(), other.to_string());
        }
        let graphql = error.extend();
        assert_eq!(
            graphql.message,
            "AI tool authority is temporarily unavailable"
        );
        let extensions = serde_json::to_value(&graphql.extensions).expect("extensions");
        assert_eq!(
            extensions,
            serde_json::json!({"code": "AI_TOOL_AUTHORITY_UNAVAILABLE"})
        );
    }

    #[test]
    fn tool_execution_authority_unavailable_is_content_free_and_not_a_denial() {
        let unavailable = crate::ToolExecutionError::AuthorityUnavailable;
        assert_eq!(
            unavailable.to_string(),
            "tool authority is temporarily unavailable"
        );
        assert_ne!(
            unavailable.to_string(),
            crate::ToolExecutionError::Authorization.to_string()
        );
        assert_ne!(
            unavailable.to_string(),
            crate::ToolExecutionError::RequestContext.to_string()
        );
    }

    #[test]
    fn classifications_are_distinct_and_never_include_payload_text() {
        let errors = [
            AiError::InvalidConfiguration("secret-configuration-detail".to_owned()),
            AiError::AlreadyExists("secret-resource".to_owned()),
            AiError::NotFound,
            AiError::Conflict,
            AiError::RetryRefused(AiRetryRefusalReason::Uncertain),
            AiError::Forbidden,
            AiError::RecentMfaRequired,
            AiError::EgressDenied,
            AiError::BudgetDenied,
            AiError::PreTransportBudgetDenied,
            AiError::PreTransportProviderFailed,
            AiError::PreTransportToolSourceUnavailable,
            AiError::InvalidInput("secret-input".to_owned()),
            AiError::InvalidProviderEndpointPath(AiProviderEndpointPathError::OriginRequired),
            AiError::ResultBudgetExceeded,
            AiError::ReauthorizationFailed,
            AiError::ToolExecutionFailed,
            AiError::ToolAuthorityUnavailable,
            AiError::ProviderFailed,
            AiError::ProviderExecutionLimit,
            AiError::ProviderUsageIncomplete,
            AiError::ProviderUsageInvalid,
            AiError::StatelessNativeItemRejected,
            AiError::SessionExecutionUnbound,
            AiError::SessionExecutionUnavailable,
            AiError::RuntimeNotReady,
            AiError::PersistenceFailed,
            AiError::ProviderSessionDeferred,
        ];
        let mut seen = std::collections::BTreeSet::new();
        for error in &errors {
            let class = error.classification();
            assert!(seen.insert(class), "duplicate classification {class}");
            assert!(!class.is_empty() && !class.contains("secret"));
            assert!(
                class
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            );
        }
        assert_eq!(AiError::BudgetDenied.classification(), "budget_denied");
        assert_ne!(
            AiError::BudgetDenied.classification(),
            AiError::PreTransportBudgetDenied.classification()
        );
    }
}
