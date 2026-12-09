use agql_auth::{PrincipalReference, PrincipalReferenceKind};
use std::sync::Arc;

/// Stable, safe reason code recorded when queued or waiting work carries a
/// delegated or sessionless stored principal reference.
pub(crate) const DELEGATED_REFERENCE_CODE: &str = "principal_reference_delegated";

/// Whether a stored or request principal reference must not act as the user
/// behind it.
///
/// This is the one predicate behind both request-root refusal and stored
/// reference refusal. A user-session reference is refused when its grant kind
/// is `Sessionless` or `SessionBoundDelegation`, or when it has no grant kind
/// but still carries an actor subject or an exact operation binding. Current
/// resolution maps such a reference to the parent user session, dropping its
/// narrowing. A resource binding alone is not refused: ordinary user sessions
/// carry one. API-token references are never refused here.
pub(crate) fn is_delegated_reference(reference: &PrincipalReference) -> bool {
    if reference.kind != PrincipalReferenceKind::UserSession {
        return false;
    }
    match reference.grant_kind {
        Some(
            agql_auth::AccessTokenGrantKind::Sessionless
            | agql_auth::AccessTokenGrantKind::SessionBoundDelegation,
        ) => true,
        Some(agql_auth::AccessTokenGrantKind::UserSession) => false,
        None => reference.actor_subject.is_some() || reference.operation.is_some(),
    }
}

/// Private resolver handle that enforces stored-reference identity, expiry and
/// narrowing before returning authority to an engine service.
#[derive(Clone)]
pub(crate) struct AiCurrentPrincipalResolver {
    resolver: Arc<dyn agql_auth::CurrentPrincipalResolver>,
    clock: Arc<dyn agql_auth::Clock>,
}

impl From<Arc<dyn agql_auth::CurrentPrincipalResolver>> for AiCurrentPrincipalResolver {
    fn from(resolver: Arc<dyn agql_auth::CurrentPrincipalResolver>) -> Self {
        Self {
            resolver,
            clock: Arc::new(agql_auth::SystemClock),
        }
    }
}

impl AsRef<AiCurrentPrincipalResolver> for AiCurrentPrincipalResolver {
    fn as_ref(&self) -> &AiCurrentPrincipalResolver {
        self
    }
}

impl AiCurrentPrincipalResolver {
    pub(crate) fn with_clock(mut self, clock: Arc<dyn agql_auth::Clock>) -> Self {
        self.clock = clock;
        self
    }
    async fn resolve_current_reference(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<agql_auth::ResolvedPrincipal> {
        if is_delegated_reference(reference) {
            return Err(agql_auth::AuthError::Forbidden);
        }
        let resolved = self.resolver.resolve(reference).await?;
        if resolved.reference() != reference
            || reference.expires_at.is_some_and(|expiry| {
                expiry <= resolved.resolved_at() || expiry <= self.clock.now()
            })
        {
            return Err(agql_auth::AuthError::Forbidden);
        }
        Ok(resolved)
    }
}

/// The only way the engine resolves a principal reference for authority.
///
/// Releases before 0.130.0 could persist a delegated or sessionless request
/// credential's reference on a run or on session-title work. Workers resolve
/// stored references to the user session behind them, so this refuses the
/// delegated shape before the host resolver is called, with the same
/// non-transient error an expired or revoked reference produces. Callers map
/// the error exactly as they map any other resolution failure, so these rows
/// fail through the expired-reference path.
pub(crate) async fn resolve_current_reference(
    resolver: &AiCurrentPrincipalResolver,
    reference: &PrincipalReference,
) -> agql_auth::AuthResult<agql_auth::ResolvedPrincipal> {
    resolver.resolve_current_reference(reference).await
}

/// Whether a resolution is for exactly the requested reference and keeps its
/// principal kind and subject. Periodic stream reauthorization applies it so a
/// resolver cannot switch the principal mid-stream.
pub(crate) fn resolved_identity_matches(
    resolved: &agql_auth::ResolvedPrincipal,
    reference: &PrincipalReference,
) -> bool {
    let current = resolved.principal().reference();
    resolved.reference() == reference
        && current.kind == reference.kind
        && current.subject == reference.subject
}
