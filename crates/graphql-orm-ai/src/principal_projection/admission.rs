use super::projection::AiPrincipalProjection;
use super::resolution::{
    AiCurrentPrincipalResolver, is_delegated_reference, resolve_current_reference,
    resolved_identity_matches,
};
use crate::AiError;
use agql_auth::{AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference};
use std::sync::Arc;

/// Refuses a request credential that must not act as the user behind it.
///
/// Current-principal resolution maps a session-bound delegation to the parent
/// user session it is bound to, which drops the delegation's actor, resource
/// and operation narrowing. A sessionless grant has no session to resolve.
/// Approval, proposal, run-control, tool-result preview and stream roots
/// rehydrate their caller this way before deciding or disclosing, so they
/// accept neither grant, as run issuance does. Message submission persists the
/// caller's reference for workers to resolve the same way, so every session
/// root, and the inbox page, refuses them too, whether or not run
/// authorization or submission admission is installed. A credential with no grant kind
/// that still carries an actor or an exact operation binding is narrowed the
/// same way and is refused before it reaches the host resolver. A resource
/// binding alone is not refused: ordinary user sessions carry one. The refusal
/// carries no reason.
pub(crate) fn refuse_delegated_request(principal: &AuthPrincipal) -> Result<(), AiError> {
    if matches!(principal, AuthPrincipal::User(_)) && is_delegated_reference(&principal.reference())
    {
        return Err(AiError::ReauthorizationFailed);
    }
    Ok(())
}

/// The reference a request root resolves for its caller, after
/// `refuse_delegated_request`.
pub(crate) fn request_admission_reference(
    projection: Option<&AiPrincipalProjection>,
    principal: &AuthPrincipal,
) -> Result<PrincipalReference, AiError> {
    refuse_delegated_request(principal)?;
    admission_reference(projection, principal)
}

/// The reference an admitting service persists or resolves for a caller.
pub(super) fn admission_reference(
    projection: Option<&AiPrincipalProjection>,
    principal: &AuthPrincipal,
) -> Result<PrincipalReference, AiError> {
    match projection {
        Some(projection) => projection.project(principal),
        None => Ok(principal.reference()),
    }
}

/// Admits a durable stream. Delegated and sessionless credentials are refused
/// because the stream refreshes its principal through the resolver. Without a
/// projection the caller's own principal
/// and reference are used, unchanged. With one, the projected reference is
/// strictly resolved before the first page and must come back exactly, for the
/// same principal kind and subject; the stream starts from that current
/// principal and periodically re-resolves the projected reference.
pub(crate) async fn admit_stream(
    projection: Option<&AiPrincipalProjection>,
    resolver: &AiCurrentPrincipalResolver,
    principal: AuthPrincipal,
) -> Result<(PrincipalReference, AuthPrincipal), AiError> {
    refuse_delegated_request(&principal)?;
    let Some(projection) = projection else {
        return Ok((principal.reference(), principal));
    };
    let reference = projection.project(&principal)?;
    let resolved = resolve_current_reference(resolver, &reference)
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
    // Stream services carry no injected clock; the system clock bounds the
    // initial admission like the submission check, with a small skew allowance
    // for resolvers that stamp their own clock.
    let now = time::OffsetDateTime::now_utc();
    if !resolved_identity_matches(&resolved, &reference)
        || resolved.resolved_at() > now + MAXIMUM_STREAM_RESOLUTION_SKEW
        || reference.expires_at.is_some_and(|expiry| expiry <= now)
    {
        return Err(AiError::ReauthorizationFailed);
    }
    Ok((reference, resolved.into_principal()))
}

const MAXIMUM_STREAM_RESOLUTION_SKEW: time::Duration = time::Duration::seconds(5);

/// Opt-in strict resolution of a new submission's reference before any write.
#[derive(Clone)]
pub(crate) struct AiSubmissionAdmission {
    resolver: AiCurrentPrincipalResolver,
    clock: Arc<dyn Clock>,
}

impl AiSubmissionAdmission {
    pub(crate) fn new(resolver: Arc<dyn CurrentPrincipalResolver>, clock: Arc<dyn Clock>) -> Self {
        Self {
            resolver: AiCurrentPrincipalResolver::from(resolver).with_clock(clock.clone()),
            clock,
        }
    }

    /// Requires the host resolver to return exactly this live reference.
    pub(crate) async fn admit(&self, reference: &PrincipalReference) -> Result<(), AiError> {
        let resolved = resolve_current_reference(self.resolver.as_ref(), reference)
            .await
            .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if resolved.reference() != reference
            || resolved.resolved_at() > now
            || reference.expires_at.is_some_and(|expiry| expiry <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }
}
