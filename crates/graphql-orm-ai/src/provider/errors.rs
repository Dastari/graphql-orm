use std::fmt;

use thiserror::Error;

/// Provider adapter error. Diagnostic text must never contain credentials or
/// raw sensitive payloads.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ProviderError {
    /// Provider configuration is invalid.
    #[error("invalid provider configuration: {0}")]
    InvalidConfiguration(String),
    /// The configured URL path does not satisfy this adapter's endpoint contract.
    #[error("invalid provider endpoint path: {0}")]
    InvalidEndpointPath(#[from] crate::AiProviderEndpointPathError),
    /// Request failed bounded provider-neutral validation.
    #[error("invalid provider request")]
    InvalidRequest,
    /// Credential resolution failed closed.
    #[error("provider credential unavailable")]
    CredentialUnavailable,
    /// Exact provider/built-in/attachment egress proof was absent or stale.
    #[error("provider egress denied")]
    EgressDenied,
    /// Exact atomic budget-reservation proof was absent, stale, or mismatched.
    #[error("provider budget denied")]
    BudgetDenied,
    /// Capability is not supported by this adapter/model.
    #[error("provider capability unsupported")]
    Unsupported,
    /// Request was rate limited.
    #[error("provider rate limited")]
    RateLimited,
    /// Retryable remote/transport failure.
    #[error("provider temporarily unavailable")]
    Unavailable,
    /// Provider rejected safe request metadata.
    #[error("provider rejected request")]
    Rejected,
    /// Current protected tool source became unavailable at the delivery checkpoint. This proves
    /// no dispatch only when carried by `RejectedBeforeDispatch`; after possible transport the
    /// owning executor keeps the reservation uncertain and permits no automatic effect replay.
    #[error("provider protected tool source is unavailable")]
    ToolSourceUnavailable,
    /// A completed, metered stateless turn contained one provider-native item
    /// that the adapter's deployment contract proves was contained outside
    /// the admitted host tool surface.
    ///
    /// Adapters must emit this only as the terminal stream error after
    /// authoritative usage and completion events. The call executor performs
    /// the remaining stateless/no-answer/no-tool proof before promoting it to
    /// [`AiError::StatelessNativeItemRejected`]. A parse error, incomplete
    /// stream, retained turn, or uncontained native operation is
    /// [`Self::Rejected`] or another ordinary uncertain provider error.
    ///
    /// [`AiError::StatelessNativeItemRejected`]: crate::AiError::StatelessNativeItemRejected
    #[error("stateless provider-native item rejected")]
    StatelessNativeItemRejected,
    /// A newly bound empty retained thread failed a closed activation check.
    #[error("provider newly-bound turn rejected: {0}")]
    NewlyBoundTurnRejected(AiProviderBoundTurnRejection),
    /// A retained thread failed before business input crossed the turn boundary.
    #[error("provider retained turn rejected before dispatch: {0}")]
    RetainedTurnRejected(AiProviderRetainedTurnRejection),
    /// Fresh executable evidence refused a local harness launch before any
    /// session or model operation. Carries only a closed content-free reason.
    #[error("provider launch refused: {0}")]
    LaunchRefused(AiProviderLaunchRefusal),
    /// The adapter refused to resume a stored provider session before it
    /// started a process for the turn or sent anything, and it did not change
    /// the stored session. A later turn can resume the same session.
    ///
    /// The executor honours this only inside
    /// [`AiProviderDispatchOutcome::RejectedBeforeDispatch`], and only for a
    /// turn that resumed an idle session. The binding then stays active
    /// instead of being cleaned up. Return it only where all of the above is
    /// certain. Return [`Self::RateLimited`], or the error that applies, in
    /// every other case, also when a launch was attempted and failed.
    ///
    /// [`AiProviderDispatchOutcome::RejectedBeforeDispatch`]: crate::AiProviderDispatchOutcome::RejectedBeforeDispatch
    #[error("provider refused before using the retained session: {0}")]
    RetainedSessionUnused(AiProviderUnusedSessionReason),
    /// No registered adapter serves the requested provider kind and profile.
    /// Nothing was sent, and no other adapter was tried.
    #[error("provider adapter is not registered")]
    UnknownAdapter,
    /// Stream was cancelled.
    #[error("provider stream cancelled")]
    Cancelled,
    /// Provider adapter supplied a closed content-free operational category.
    #[error("provider operation failed: {0}")]
    Classified(AiProviderFailureCategory),
}

impl ProviderError {
    /// Returns a bounded content-free diagnostic category.
    ///
    /// This value is suitable for operational metrics and logs. It never
    /// contains provider text, prompts, output, tool arguments/results,
    /// credentials, cursors, endpoints, or authorization details.
    pub const fn safe_category(&self) -> AiProviderFailureCategory {
        match self {
            Self::LaunchRefused(_)
            | Self::UnknownAdapter
            | Self::InvalidConfiguration(_)
            | Self::InvalidEndpointPath(_)
            | Self::InvalidRequest
            | Self::CredentialUnavailable
            | Self::EgressDenied
            | Self::BudgetDenied
            | Self::Unsupported
            | Self::Rejected
            | Self::ToolSourceUnavailable
            | Self::StatelessNativeItemRejected
            | Self::NewlyBoundTurnRejected(_) => AiProviderFailureCategory::ProviderRejection,
            Self::RetainedTurnRejected(_) => AiProviderFailureCategory::RetainedResumeRejection,
            Self::RateLimited | Self::RetainedSessionUnused(_) => {
                AiProviderFailureCategory::RateLimit
            }
            Self::Unavailable => AiProviderFailureCategory::TransportUnavailable,
            Self::Cancelled => AiProviderFailureCategory::Cancellation,
            Self::Classified(category) => *category,
        }
    }
}

/// Closed operational diagnosis for a failed provider turn.
///
/// The category does not determine retry or terminal semantics. In
/// particular, callers must still use `RecoveryRequired` whenever provider
/// execution may have occurred.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AiProviderFailureCategory {
    /// A local provider process exited before a proven completion.
    ProcessExit,
    /// A bounded provider operation timed out.
    Timeout,
    /// Provider transport was unavailable.
    TransportUnavailable,
    /// Provider rate limiting denied or interrupted the request.
    RateLimit,
    /// Provider rejected the reviewed request or capability.
    ProviderRejection,
    /// A strict provider protocol contract was violated.
    ProtocolViolation,
    /// A provider-issued dynamic-tool call or argument set was invalid.
    InvalidDynamicToolCall,
    /// A retained provider thread rejected exact resume.
    RetainedResumeRejection,
    /// Owner cancellation won the provider boundary.
    Cancellation,
    /// Durable persistence or a run/provider-session fence was lost.
    PersistenceFenceLoss,
    /// The provider reached its configured execution-round ceiling.
    ExecutionLimit,
    /// The provider did not report complete authoritative usage.
    UsageIncomplete,
    /// Aggregate provider usage did not satisfy its accounting contract.
    UsageInvalid,
    /// A provider exceeded the bounded wire frame or cumulative byte limit.
    ProtocolFrameLimit,
    /// A provider notification did not belong to the active session.
    ProtocolSessionMismatch,
    /// A provider changed the frozen model or reasoning effort.
    ProtocolModelMismatch,
    /// A provider response failed correlation or completion checks.
    ProtocolResponse,
    /// A native internal reload failed its bounded acknowledgement contract.
    ProtocolInternalReload,
    /// A native broker message failed the frozen SDK contract.
    ProtocolSdk,
    /// A native tool notification failed its correlated lifecycle contract.
    ProtocolToolLifecycle,
    /// A provider announced a native tool outside the admitted broker surface.
    ProtocolNativeTool,
    /// A provider announced unaccounted side inference or compaction.
    ProtocolSideInference,
    /// A provider announced unexpected background activity.
    ProtocolBackgroundActivity,
    /// A provider sent an unsupported notification; its text is never retained.
    ProtocolUnknownNotification,
}

impl AiProviderFailureCategory {
    /// Stable bounded machine code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProcessExit => "provider_process_exit",
            Self::Timeout => "provider_timeout",
            Self::TransportUnavailable => "provider_transport_unavailable",
            Self::RateLimit => "provider_rate_limit",
            Self::ProviderRejection => "provider_rejection",
            Self::ExecutionLimit => "provider_execution_limit",
            Self::UsageIncomplete => "provider_usage_incomplete",
            Self::UsageInvalid => "provider_usage_invalid",
            Self::ProtocolViolation => "provider_protocol_violation",
            Self::ProtocolFrameLimit => "provider_protocol_frame_limit",
            Self::ProtocolSessionMismatch => "provider_protocol_session_mismatch",
            Self::ProtocolModelMismatch => "provider_protocol_model_mismatch",
            Self::ProtocolResponse => "provider_protocol_response",
            Self::ProtocolInternalReload => "provider_protocol_internal_reload",
            Self::ProtocolSdk => "provider_protocol_sdk",
            Self::ProtocolToolLifecycle => "provider_protocol_tool_lifecycle",
            Self::ProtocolNativeTool => "provider_protocol_native_tool",
            Self::ProtocolSideInference => "provider_protocol_side_inference",
            Self::ProtocolBackgroundActivity => "provider_protocol_background_activity",
            Self::ProtocolUnknownNotification => "provider_protocol_unknown_notification",
            Self::InvalidDynamicToolCall => "invalid_dynamic_tool_call",
            Self::RetainedResumeRejection => "retained_thread_resume_rejection",
            Self::Cancellation => "provider_cancellation",
            Self::PersistenceFenceLoss => "provider_persistence_fence_loss",
        }
    }
}

/// Content-free phase that rejected a newly bound empty retained-thread turn.
///
/// The value identifies only the closed activation check that failed. It never
/// includes cursors, prompts, tool names, arguments, results, or provider
/// payloads and is safe for host metrics and ordinary errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AiProviderBoundTurnRejection {
    /// The opened session was not marked as a newly bound empty thread.
    ActivationNotNewlyBound,
    /// The opened session claim did not match the exact run binding or
    /// registration identity.
    OpenedSessionMismatch,
    /// The turn model did not match the frozen registration model.
    ModelMismatch,
    /// No process entry existed for the exact run binding.
    ProcessBindingMissing,
    /// The process was frozen to a different registration identity.
    RegistrationIdentityMismatch,
    /// The exact process had already been poisoned.
    ProcessPoisoned,
    /// Another turn was already active on the exact process.
    TurnAlreadyActive,
    /// The opened cursor fingerprint did not match the frozen empty thread.
    CursorFingerprintMismatch,
    /// The turn bootstrap fingerprint did not match the frozen empty thread.
    BootstrapFingerprintMismatch,
    /// The turn reasoning effort did not match the frozen empty thread.
    ReasoningEffortMismatch,
    /// The turn's dynamic-tool definitions did not match the frozen set.
    FrozenDefinitionMismatch,
    /// The empty-thread activation was vacant, still creating, or already
    /// consumed.
    ActivationUnavailable,
}

impl AiProviderBoundTurnRejection {
    /// Stable bounded machine code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActivationNotNewlyBound => "provider_bound_turn_activation_not_newly_bound",
            Self::OpenedSessionMismatch => "provider_bound_turn_opened_session_mismatch",
            Self::ModelMismatch => "provider_bound_turn_model_mismatch",
            Self::ProcessBindingMissing => "provider_bound_turn_process_binding_missing",
            Self::RegistrationIdentityMismatch => {
                "provider_bound_turn_registration_identity_mismatch"
            }
            Self::ProcessPoisoned => "provider_bound_turn_process_poisoned",
            Self::TurnAlreadyActive => "provider_bound_turn_already_active",
            Self::CursorFingerprintMismatch => "provider_bound_turn_cursor_fingerprint_mismatch",
            Self::BootstrapFingerprintMismatch => {
                "provider_bound_turn_bootstrap_fingerprint_mismatch"
            }
            Self::ReasoningEffortMismatch => "provider_bound_turn_reasoning_effort_mismatch",
            Self::FrozenDefinitionMismatch => "provider_bound_turn_frozen_definition_mismatch",
            Self::ActivationUnavailable => "provider_bound_turn_activation_unavailable",
        }
    }
}

impl fmt::Display for AiProviderBoundTurnRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Closed reason why a local harness launch was refused before any session or
/// model operation.
///
/// The value is neutral between harnesses. An adapter maps its own executable
/// evidence to it and never includes a path, raw output, or version text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AiProviderLaunchRefusal {
    /// The observed release is outside the reviewed allow-list.
    VersionUnsupported,
    /// The launcher supplied no fresh executable evidence.
    EvidenceMissing,
    /// The version output did not have the strict reviewed format.
    VersionUnreadable,
    /// The probe or the launch failed or exceeded its deadline.
    ProbeFailed,
    /// The observed image differs from the reviewed registration.
    IdentityMismatch,
}

impl AiProviderLaunchRefusal {
    /// Stable bounded machine code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VersionUnsupported => "provider_launch_version_unsupported",
            Self::EvidenceMissing => "provider_launch_evidence_missing",
            Self::VersionUnreadable => "provider_launch_version_unreadable",
            Self::ProbeFailed => "provider_launch_probe_failed",
            Self::IdentityMismatch => "provider_launch_identity_mismatch",
        }
    }
}

impl fmt::Display for AiProviderLaunchRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Content-free phase that rejected a retained turn before business input.
///
/// A process adapter may emit this proof only before it writes the request
/// that contains user input. Loading a protected provider session is included
/// because that request contains no user input or application-tool request.
/// Failures during or after the turn request must remain ordinary uncertain
/// provider errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AiProviderRetainedTurnRejection {
    /// The opened session, model, or frozen registration did not match locally.
    RequestValidation,
    /// A bounded local process or concurrency admission failed before resume.
    ProcessAdmission,
    /// The exact protected cursor did not complete its correlated resume lifecycle.
    ResumeLifecycle,
    /// The actor could not prepare the exact turn frame before it was written.
    TurnPreparation,
}

impl AiProviderRetainedTurnRejection {
    /// Stable bounded machine code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RequestValidation => "provider_retained_turn_request_validation",
            Self::ProcessAdmission => "provider_retained_turn_process_admission",
            Self::ResumeLifecycle => "provider_retained_turn_resume_lifecycle",
            Self::TurnPreparation => "provider_retained_turn_preparation",
        }
    }
}

impl fmt::Display for AiProviderRetainedTurnRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Why an adapter refused a resume without using the stored session.
///
/// Carried by [`ProviderError::RetainedSessionUnused`]. The value is
/// content-free and safe for host metrics and ordinary errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AiProviderUnusedSessionReason {
    /// Every process slot, or every slot of this owner, was in use.
    AtCapacity,
    /// Another process or a deletion held the stored session for a moment.
    SessionBusy,
}

impl AiProviderUnusedSessionReason {
    /// Stable bounded machine code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AtCapacity => "provider_session_unused_at_capacity",
            Self::SessionBusy => "provider_session_unused_session_busy",
        }
    }
}

impl fmt::Display for AiProviderUnusedSessionReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl fmt::Display for AiProviderFailureCategory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Deployment-owned sink for content-free provider failure categories.
///
/// Implementations must not enrich observations with provider content,
/// principal/resource identifiers, credentials, cursors, or arbitrary error
/// strings. Recording is synchronous and infallible so diagnostics cannot
/// change authoritative run behavior.
pub trait AiProviderFailureDiagnosticSink: Send + Sync {
    /// Records one bounded provider failure category.
    fn record(&self, category: AiProviderFailureCategory);

    /// Records the closed phase that rejected a newly bound empty turn.
    ///
    /// The default records only [`AiProviderFailureCategory::ProviderRejection`].
    /// Hosts may override this method to distinguish activation, binding,
    /// cursor, bootstrap, and frozen-definition failures without observing
    /// cursors, prompts, tools, arguments, results, or provider payloads.
    fn record_newly_bound_turn_rejection(&self, reason: AiProviderBoundTurnRejection) {
        let _ = reason;
        self.record(AiProviderFailureCategory::ProviderRejection);
    }

    /// Records the closed pre-dispatch phase that rejected a retained turn.
    ///
    /// The default records only
    /// [`AiProviderFailureCategory::RetainedResumeRejection`]. Hosts may
    /// override this method to retain the closed phase without observing
    /// cursors, prompts, tools, arguments, results, or provider payloads.
    fn record_retained_turn_rejection(&self, reason: AiProviderRetainedTurnRejection) {
        let _ = reason;
        self.record(AiProviderFailureCategory::RetainedResumeRejection);
    }
}
