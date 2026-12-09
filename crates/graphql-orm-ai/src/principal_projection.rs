//! Opt-in host-bound namespace projection of authenticated principals.
//!
//! `AuthPrincipal::reference` never carries a user audience, so a host whose
//! [`CurrentPrincipalResolver`](agql_auth::CurrentPrincipalResolver) requires
//! the verified audience on every durable reference cannot resolve the
//! engine's default projection. A trusted host installs one
//! [`AiPrincipalProjection`] on each admitting service; the engine then stamps
//! the host's verified namespace into every reference it persists or resolves.

mod admission;
mod projection;
mod resolution;
#[cfg(test)]
mod tests;

pub(crate) use admission::{
    AiSubmissionAdmission, admit_stream, refuse_delegated_request, request_admission_reference,
};
pub use projection::{
    AiPrincipalNamespace, AiPrincipalProjection, AiPrincipalProjector,
    MAX_AI_PRINCIPAL_NAMESPACE_BYTES,
};
pub(crate) use resolution::{
    AiCurrentPrincipalResolver, DELEGATED_REFERENCE_CODE, is_delegated_reference,
    resolve_current_reference, resolved_identity_matches,
};
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use tests::test_delegated_references;
