//! Discovery broker core configuration and principal rehydration.

use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use time::Duration;

use crate::AiError;

#[cfg(doc)]
use super::super::authority::AI_CAPABILITY_DISCOVERY_TOO_BROAD;
use super::super::authority::{AiCapabilityAuthorityPolicy, AiCurrentCapabilityIndexSet};
use super::cache::CapabilityDiscoveryCache;

/// Discovery and loaded-capability broker with fresh authority checks.
#[derive(Clone)]
pub struct AiCapabilityDiscoveryBroker {
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(in crate::capability_delivery) current_indexes: Arc<dyn AiCurrentCapabilityIndexSet>,
    pub(super) authority: Arc<dyn AiCapabilityAuthorityPolicy>,
    pub(in crate::capability_delivery) clock: Arc<dyn Clock>,
    pub(super) loaded_ttl: Duration,
    pub(in crate::capability_delivery) discovery_cache: Option<CapabilityDiscoveryCache>,
    pub(super) maximum_discovery_authorizations: Option<usize>,
}

impl AiCapabilityDiscoveryBroker {
    /// Creates a broker with a bounded short-lived loaded handle TTL.
    ///
    /// # Errors
    ///
    /// Rejects TTLs outside one second through five minutes.
    pub fn new(
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        current_indexes: Arc<dyn AiCurrentCapabilityIndexSet>,
        authority: Arc<dyn AiCapabilityAuthorityPolicy>,
        clock: Arc<dyn Clock>,
        loaded_ttl: Duration,
    ) -> Result<Self, AiError> {
        if loaded_ttl < Duration::seconds(1) || loaded_ttl > Duration::minutes(5) {
            return Err(AiError::InvalidConfiguration(
                "loaded capability TTL is invalid".to_owned(),
            ));
        }
        Ok(Self {
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            current_indexes,
            authority,
            clock,
            loaded_ttl,
            discovery_cache: None,
            maximum_discovery_authorizations: None,
        })
    }

    /// Caps how many entries one discovery query may send to host policy:
    /// the ranked matches plus each matching entity's grouped roots (or each
    /// matching root's entity, in per-root discovery). Unset by default, so
    /// every match is evaluated.
    ///
    /// A query that matches more entries than `maximum` is refused before any
    /// policy call with [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`]. The refusal depends only on the
    /// total number of matches, permitted or not, which search latency
    /// already reflects; it never depends on a policy decision. The cap is
    /// applied before truncation so a restricted principal still receives
    /// every permitted candidate of an admitted query.
    ///
    /// # Errors
    ///
    /// Rejects a maximum of zero.
    pub fn with_maximum_discovery_authorizations(mut self, maximum: u32) -> Result<Self, AiError> {
        if maximum == 0 {
            return Err(AiError::InvalidConfiguration(
                "capability discovery authorization bound is invalid".to_owned(),
            ));
        }
        self.maximum_discovery_authorizations =
            Some(usize::try_from(maximum).unwrap_or(usize::MAX));
        Ok(self)
    }

    pub(super) async fn rehydrate(
        &self,
        reference: &PrincipalReference,
    ) -> Result<ResolvedPrincipal, AiError> {
        crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)
    }
}
