//! Provider-neutral durable provider-session binding contracts.
//!
//! A provider session is retained provider state addressed by an opaque cursor.
//! It is deliberately distinct from an in-memory warm process: process
//! ownership, pooling, admission, and idle eviction belong to a provider
//! adapter or host, while this module describes the durable, protected binding
//! needed to resume provider state without weakening run fencing.

mod binding;
mod claim;
mod cleanup;
mod deletion_router;
mod identity;
mod limits;
mod rebind;
mod service;
mod wait;

#[cfg(test)]
mod tests;

pub use binding::{
    AiProviderSessionBindRequest, AiProviderSessionBindingView, AiProviderSessionState,
    AiProviderSessionTurnPlan,
};
#[cfg(any(
    test,
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
pub(crate) use claim::AiProviderSessionActivation;
pub(crate) use claim::interrupted_turn_transcript_fingerprint;
pub use claim::{AiOpenedProviderSession, AiProviderSessionClaim, AiProviderSessionCommit};
pub use cleanup::{
    AiProviderSessionAbsenceProof, AiProviderSessionCleanupClaim, AiProviderSessionDeletionRequest,
    AiProviderSessionDeletionService,
};
pub use deletion_router::AiProviderSessionDeletionRouter;
pub use identity::{AiProviderSessionCursor, AiProviderSessionDescriptor};
pub(crate) use identity::{parse_provider_kind, provider_kind_value};
pub use limits::AiProviderSessionLimits;
pub use rebind::{
    AiProviderSessionRebindAuthorization, AiProviderSessionRunDisposition,
    AiProviderStaticOfferingResetRequest,
};
pub(crate) use rebind::{
    AiStaticOfferingResetReceipt, AiVerifiedNativeContinuation,
    MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL,
};
pub use service::AiProviderSessionService;
pub use wait::{
    AiProviderSessionParkedWait, AiProviderSessionWaitIdentity, AiProviderSessionWaitKind,
    AiProviderSessionWaitParkRequest,
};
