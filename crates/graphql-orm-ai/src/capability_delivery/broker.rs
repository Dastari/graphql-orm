//! Discovery broker configuration, current state and discovery cache.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use agql_auth::{Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use time::{Duration, OffsetDateTime};

use super::active_targets::ActiveCapabilityTargets;
use super::authority::{
    AiCapabilityAuthorityPolicy, AiCapabilityRevocationVersion, AiCurrentCapabilityIndexSet,
};
use super::candidates::IssuedSearch;
use super::refusals::stale_capability;
use super::session_binding::AiCapabilityRunBinding;
use crate::{
    AiCapabilityIndexSet, AiCapabilityIndexSetSearchResult, AiError, AiToolCatalog, AiToolId,
    GraphqlExecutionTargetRegistry,
};

#[derive(Clone)]
pub(super) struct CachedCapabilityDiscovery {
    /// The issued search, with the fence of the run its references were
    /// issued to. A cached search answers only that principal, session,
    /// run, attempt and provider session.
    issued: IssuedSearch,
    expires_at: OffsetDateTime,
}

#[derive(Clone)]
pub(super) struct CapabilityDiscoveryCache {
    pub(super) entries: Arc<Mutex<VecDeque<CachedCapabilityDiscovery>>>,
    ttl: Duration,
    maximum_searches: usize,
}

/// Discovery and loaded-capability broker with fresh authority checks.
#[derive(Clone)]
pub struct AiCapabilityDiscoveryBroker {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    current_indexes: Arc<dyn AiCurrentCapabilityIndexSet>,
    pub(super) active_targets: Option<Arc<GraphqlExecutionTargetRegistry>>,
    pub(super) active_capability_targets: Option<Arc<ActiveCapabilityTargets>>,
    pub(super) authority: Arc<dyn AiCapabilityAuthorityPolicy>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) loaded_ttl: Duration,
    pub(super) discovery_cache: Option<CapabilityDiscoveryCache>,
    pub(super) maximum_discovery_authorizations: Option<usize>,
    revocation_version: Option<Arc<dyn AiCapabilityRevocationVersion>>,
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
            active_targets: None,
            active_capability_targets: None,
            authority,
            clock,
            loaded_ttl,
            discovery_cache: None,
            maximum_discovery_authorizations: None,
            revocation_version: None,
        })
    }

    /// Binds the active logical-target schema pins checked before this broker
    /// serves discovery, browse, describe, type-expansion, or execution
    /// operations.
    ///
    /// When bound, every member index in the current index set must name a
    /// registered target whose active finished-SDL fingerprint matches the
    /// index; otherwise the broker fails closed with stale-capability
    /// rejection instead of serving metadata or admitting execution. This
    /// proves schema-pin consistency only and grants no execution authority.
    #[must_use]
    pub fn with_active_targets(mut self, targets: Arc<GraphqlExecutionTargetRegistry>) -> Self {
        self.active_targets = Some(targets);
        self
    }

    /// Binds the active [`AiToolCatalog`] capability-to-target mappings for
    /// defence-in-depth index validation.
    ///
    /// When bound, every entry and grouped entity operation in each member
    /// index that resolves to a registered capability in `catalog` must belong
    /// to that index's declared logical target; otherwise the broker fails
    /// closed with stale-capability rejection. This checks target consistency
    /// only and grants no execution authority.
    #[must_use]
    pub fn with_active_tool_catalog(mut self, catalog: &AiToolCatalog) -> Self {
        self.active_capability_targets =
            Some(Arc::new(ActiveCapabilityTargets::from_catalog(catalog)));
        self
    }

    pub(crate) fn with_active_capability_targets(
        mut self,
        targets: Arc<ActiveCapabilityTargets>,
    ) -> Self {
        self.active_capability_targets = Some(targets);
        self
    }

    pub(crate) fn has_active_targets(&self) -> bool {
        self.active_targets.is_some()
    }

    pub(crate) fn has_active_capability_targets(&self) -> bool {
        self.active_capability_targets.is_some()
    }

    pub(super) fn current_index_set(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError> {
        let indexes = self.current_indexes.current_index_set(run)?;
        if let Some(targets) = &self.active_targets
            && !indexes
                .indexes()
                .all(|index| targets.matches_schema(index.target_id(), index.schema_fingerprint()))
        {
            return Err(stale_capability());
        }
        if let Some(capability_targets) = &self.active_capability_targets
            && !indexes
                .indexes()
                .all(|index| capability_targets.matches_index(index))
        {
            return Err(stale_capability());
        }
        Ok(indexes)
    }

    /// Supplies the host's revocation version of this broker's policy and
    /// index ([`AiCapabilityRevocationVersion`]).
    ///
    /// Required for brokered subscriptions: the durable-wait service refuses
    /// to register a broker-routed wait through a broker without it, and its
    /// final admission fails closed. Other broker operations do not use it.
    #[must_use]
    pub fn with_revocation_version(
        mut self,
        version: Arc<dyn AiCapabilityRevocationVersion>,
    ) -> Self {
        self.revocation_version = Some(version);
        self
    }

    pub(crate) fn has_revocation_version(&self) -> bool {
        self.revocation_version.is_some()
    }

    /// The host's current revocation version, when one is configured.
    pub(crate) fn revocation_version(&self) -> Option<u64> {
        self.revocation_version
            .as_ref()
            .and_then(|version| version.current_version())
    }

    /// The fingerprint of the current index set for `run`, read
    /// synchronously.
    pub(crate) fn current_index_set_fingerprint(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<String, AiError> {
        Ok(self.current_index_set(run)?.fingerprint().to_owned())
    }

    /// Enables bounded process-local retention of discovery results beyond a
    /// run's own [`AiCapabilityDeliveryLimits::maximum_retained_searches`](super::AiCapabilityDeliveryLimits::maximum_retained_searches).
    ///
    /// A discover candidate is described by an opaque `candidateReference`
    /// bound to the principal reference, AI session, run, attempt and provider
    /// session that received it, so a cache entry answers only that exact
    /// run, including through a fresh or cloned [`AiCapabilityBrokerSession`](super::AiCapabilityBrokerSession).
    /// A later run, or another attempt of the same run, discovers again: a
    /// reference never crosses runs. Only admitted discovery candidates are
    /// retained, server-side; describe still checks the current index,
    /// rehydrates the principal and authorizes the candidate, then issues a
    /// new short-lived binding. Execution bindings, permissions, browse
    /// results and tool results are never cached here. Cloned brokers share
    /// this cache; replacing the broker starts it empty. Entries expire after
    /// an absolute TTL and the oldest searches are evicted at capacity. The
    /// cache is disabled unless this builder is called.
    ///
    /// # Errors
    ///
    /// Rejects TTLs outside one second through seven days or capacities outside
    /// one through 1,024 searches. Each search retains the canonical search bounds.
    pub fn with_discovery_cache(
        mut self,
        ttl: Duration,
        maximum_searches: u16,
    ) -> Result<Self, AiError> {
        if ttl < Duration::seconds(1)
            || ttl > Duration::days(7)
            || !(1..=1_024).contains(&maximum_searches)
        {
            return Err(AiError::InvalidConfiguration(
                "capability discovery cache bounds are invalid".to_owned(),
            ));
        }
        self.discovery_cache = Some(CapabilityDiscoveryCache {
            entries: Arc::new(Mutex::new(VecDeque::new())),
            ttl,
            maximum_searches: usize::from(maximum_searches),
        });
        Ok(self)
    }

    /// Caps the authorized view of one discovery query and the size of each
    /// host policy batch. Unset by default: no view is refused and policy
    /// batches hold at most [`AI_CAPABILITY_BROWSE_POLICY_BATCH`](super::AI_CAPABILITY_BROWSE_POLICY_BATCH) decisions.
    ///
    /// Every ranked match is decided, in rank order, in policy batches of at
    /// most `maximum` decisions (and never more than
    /// [`AI_CAPABILITY_BROWSE_POLICY_BATCH`](super::AI_CAPABILITY_BROWSE_POLICY_BATCH)); an entity whose grouped roots
    /// exceed a batch is decided alone, split across policy calls of at most
    /// that size. A query whose authorized view (the
    /// admitted matches with their admitted grouped roots and, in per-root
    /// discovery, each admitted entity) exceeds `maximum` is refused with
    /// [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`](super::AI_CAPABILITY_DISCOVERY_TOO_BROAD). Denied matches never count
    /// towards it, so the refusal depends only on what the principal may
    /// see. The guarantee covers the response, not timing: policy work grows
    /// with the hidden matches decided. The ceiling is applied before
    /// truncation, so a restricted principal still receives every permitted
    /// candidate of an admitted query.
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

    pub(super) fn cache_discovery(&self, issued: &IssuedSearch) {
        let Some(cache) = &self.discovery_cache else {
            return;
        };
        let now = self.clock.now();
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.expires_at > now);
        entries.push_back(CachedCapabilityDiscovery {
            issued: issued.clone(),
            expires_at: now + cache.ttl,
        });
        while entries.len() > cache.maximum_searches {
            entries.pop_front();
        }
    }

    /// The cached snapshot that issued `reference` for `capability_id` under
    /// exactly `fence`, with the reference's visible fingerprint.
    pub(super) fn cached_discovery(
        &self,
        fence: &str,
        capability_id: &AiToolId,
        reference: &str,
    ) -> Option<(Arc<AiCapabilityIndexSetSearchResult>, String)> {
        let cache = self.discovery_cache.as_ref()?;
        let now = self.clock.now();
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.expires_at > now);
        entries
            .iter()
            .rev()
            .find_map(|entry| entry.issued.resolve(capability_id, reference, fence))
    }

    /// Like [`Self::rehydrate`], for a durable wait: an unavailable identity
    /// service is not a refusal.
    pub(super) async fn rehydrate_durable(
        &self,
        reference: &PrincipalReference,
    ) -> Result<ResolvedPrincipal, AiError> {
        crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|error| crate::principal_projection::durable_resolution_failure(&error))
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
