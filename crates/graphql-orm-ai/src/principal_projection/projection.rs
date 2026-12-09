use crate::AiError;
use agql_auth::{AuthPrincipal, PrincipalReference, PrincipalReferenceKind};
use std::fmt;
use std::sync::Arc;

/// Maximum UTF-8 byte length of a projected principal namespace.
pub const MAX_AI_PRINCIPAL_NAMESPACE_BYTES: usize = 256;

/// Validated, nonsecret host namespace such as a verified token audience.
///
/// A namespace is identity metadata, never a credential. It is 1 to
/// [`MAX_AI_PRINCIPAL_NAMESPACE_BYTES`] bytes, has no control characters and
/// no leading or trailing whitespace. `Debug` prints only its length.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct AiPrincipalNamespace(String);

impl AiPrincipalNamespace {
    /// Validates a host namespace.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, oversized,
    /// whitespace-padded or control-character value. The value is not echoed.
    pub fn new(value: impl Into<String>) -> Result<Self, AiError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > MAX_AI_PRINCIPAL_NAMESPACE_BYTES
            || value.trim() != value
            || value.chars().any(char::is_control)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI principal namespace".to_owned(),
            ));
        }
        Ok(Self(value))
    }

    /// Returns the namespace.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AiPrincipalNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Abbreviated to the length so logs never carry host realm names.
        write!(f, "AiPrincipalNamespace(<{} bytes>)", self.0.len())
    }
}

/// Trusted host seam naming the namespace an authenticated principal was
/// verified against.
///
/// Implementations are pure functions of the already-authenticated principal
/// and host configuration: no I/O, no request-global or mutable state.
/// Returning an error refuses admission. The projector can only choose a
/// namespace; identity, grant, bindings and expiry are preserved by the engine.
///
/// The engine cannot prove the host verified the namespace. It proves only
/// that nothing else in the reference changed. Current resolution through the
/// host's strict resolver remains authoritative.
pub trait AiPrincipalProjector: Send + Sync {
    /// Returns the verified namespace for this principal.
    ///
    /// # Errors
    ///
    /// Any error refuses admission. The engine reports it as
    /// [`AiError::ReauthorizationFailed`] without its detail.
    fn namespace(&self, principal: &AuthPrincipal) -> Result<AiPrincipalNamespace, AiError>;
}

struct FixedNamespace(AiPrincipalNamespace);

impl AiPrincipalProjector for FixedNamespace {
    fn namespace(&self, _principal: &AuthPrincipal) -> Result<AiPrincipalNamespace, AiError> {
        Ok(self.0.clone())
    }
}

/// Engine-enforced host namespace projection, shared by every admitting
/// service through [`Arc`].
///
/// [`Self::project`] returns `principal.reference()` with only `audience` set:
///
/// - a user-session reference gains the namespace as its audience;
/// - an API-token reference keeps its own audience, which must already equal
///   the namespace (a projection never rebinds a token);
/// - an existing, different audience is refused.
///
/// Kind, subject, session/token/family IDs, grant kind, session version,
/// tenant/resource/actor/operation/correlation bindings and the exact
/// `expires_at` are unchanged. Projection never extends a deadline; compose it
/// with [`crate::AiRunAuthorization`] for bounded run lifetimes.
#[derive(Clone)]
pub struct AiPrincipalProjection {
    projector: Arc<dyn AiPrincipalProjector>,
}

impl AiPrincipalProjection {
    /// Installs a host projector.
    pub fn new(projector: Arc<dyn AiPrincipalProjector>) -> Self {
        Self { projector }
    }

    /// Stamps one fixed namespace, for hosts with a single verified audience.
    pub fn fixed(namespace: AiPrincipalNamespace) -> Self {
        Self::new(Arc::new(FixedNamespace(namespace)))
    }

    /// Projects an authenticated principal into its namespace-bound reference.
    ///
    /// Hosts use this for their own runtime calls so they persist exactly the
    /// reference the services do.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] when the projector refuses
    /// or the namespace contradicts an existing audience binding.
    pub fn project(&self, principal: &AuthPrincipal) -> Result<PrincipalReference, AiError> {
        let namespace = self
            .projector
            .namespace(principal)
            .map_err(|_| AiError::ReauthorizationFailed)?;
        let mut reference = principal.reference();
        match (&reference.kind, reference.audience.as_deref()) {
            (_, Some(existing)) if existing == namespace.as_str() => {}
            (PrincipalReferenceKind::UserSession, None) => {
                reference.audience = Some(namespace.0);
            }
            _ => return Err(AiError::ReauthorizationFailed),
        }
        Ok(reference)
    }
}

impl fmt::Debug for AiPrincipalProjection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiPrincipalProjection")
            .finish_non_exhaustive()
    }
}
