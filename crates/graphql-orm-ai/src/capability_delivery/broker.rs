//! Discovery, loading, caching, and fresh re-authorization broker.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use agql_auth::{Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    AiCapabilityIndexEntry, AiCapabilityIndexSet, AiCapabilityIndexSetSearchResult,
    AiCapabilityKind, AiCapabilitySearchQuery, AiError, AiSessionId, AiToolId,
};

#[cfg(doc)]
use super::AI_CAPABILITY_STALE;
use super::arguments::{invalid_operation, stale_capability};
use super::authority::{
    AI_CAPABILITY_DISCOVERY_TOO_BROAD, AiCapabilityAuthorityPolicy, AiCurrentCapabilityIndexSet,
};
use super::binding::{
    AiCapabilityRunBinding, AiLoadedCapabilityBinding, AiLoadedCapabilityOperation, LoadedTarget,
    discovery_reference_fingerprint, principal_reference_fingerprint, valid_binding_value,
    verify_search_binding,
};

#[derive(Clone)]
struct CachedCapabilityDiscovery {
    principal_fingerprint: String,
    session_id: AiSessionId,
    search: AiCapabilityIndexSetSearchResult,
    expires_at: OffsetDateTime,
}

#[derive(Clone)]
pub(super) struct CapabilityDiscoveryCache {
    entries: Arc<Mutex<VecDeque<CachedCapabilityDiscovery>>>,
    ttl: Duration,
    maximum_searches: usize,
}

/// Discovery and loaded-capability broker with fresh authority checks.
#[derive(Clone)]
pub struct AiCapabilityDiscoveryBroker {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) current_indexes: Arc<dyn AiCurrentCapabilityIndexSet>,
    authority: Arc<dyn AiCapabilityAuthorityPolicy>,
    pub(super) clock: Arc<dyn Clock>,
    loaded_ttl: Duration,
    pub(super) discovery_cache: Option<CapabilityDiscoveryCache>,
    maximum_discovery_authorizations: Option<usize>,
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

    /// Enables bounded process-local reuse of discovery candidates across runs.
    ///
    /// Cache entries belong to one principal reference and AI session. Only
    /// authority-neutral discovery metadata is retained: describe still checks
    /// the current index, rehydrates the principal and authorizes the candidate,
    /// then issues a new short-lived binding for the current fenced run.
    /// Execution bindings, permissions and tool results are never cached here.
    /// Cloned brokers share this cache; replacing the broker starts it empty.
    /// Entries expire after an absolute TTL and the oldest searches are evicted
    /// at capacity. The cache is disabled unless this builder is called.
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

    pub(super) fn cache_discovery(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        search: &AiCapabilityIndexSetSearchResult,
    ) {
        let Some(cache) = &self.discovery_cache else {
            return;
        };
        let now = self.clock.now();
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.expires_at > now);
        entries.push_back(CachedCapabilityDiscovery {
            principal_fingerprint: discovery_reference_fingerprint(principal_reference),
            session_id: run.session_id,
            search: search.clone(),
            expires_at: now + cache.ttl,
        });
        while entries.len() > cache.maximum_searches {
            entries.pop_front();
        }
    }

    pub(super) fn cached_discovery(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        capability_id: &AiToolId,
        candidate_fingerprint: &str,
    ) -> Option<AiCapabilityIndexSetSearchResult> {
        let cache = self.discovery_cache.as_ref()?;
        let now = self.clock.now();
        let fingerprint = discovery_reference_fingerprint(principal_reference);
        let mut entries = cache.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.expires_at > now);
        entries
            .iter()
            .rev()
            .find(|entry| {
                entry.principal_fingerprint == fingerprint
                    && entry.session_id == run.session_id
                    && entry.search.candidates.iter().any(|candidate| {
                        &candidate.id == capability_id
                            && candidate.entry_fingerprint == candidate_fingerprint
                    })
            })
            .map(|entry| entry.search.clone())
    }

    /// Searches current model-safe metadata after rehydrating the principal
    /// and applying current host policy to every candidate.
    ///
    /// Policy runs over the complete ranking through
    /// [`AiCapabilityAuthorityPolicy::authorize_discovery`] and the result
    /// ceiling is applied afterwards, so the result holds the highest-ranked
    /// candidates the principal may use. Each decision must name the exact
    /// ranked entry it decides. The result carries no score, count or
    /// continuation that could reveal unpermitted entries.
    ///
    /// # Errors
    ///
    /// Fails closed on rehydration, index, or policy failure, and with
    /// [`AiError::Forbidden`] when the batch decisions do not match the
    /// ranking one to one. Returns [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`] when a configured authorization
    /// bound is exceeded. Search grants no load or execution authority.
    pub async fn search(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        query: &AiCapabilitySearchQuery,
    ) -> Result<AiCapabilityIndexSetSearchResult, AiError> {
        self.search_admitted(principal_reference, run, query, false, |_| true)
            .await
    }

    /// [`Self::search`] over the entries `admit` accepts. An entry `admit`
    /// refuses is removed before the authorization bound and before host
    /// policy, exactly as if the index did not hold it. With `per_root`, an
    /// entity entry is replaced by the root entries it groups
    /// ([`AiCapabilityIndexSet::ranked_operation_matches`]).
    pub(super) async fn search_admitted(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        query: &AiCapabilitySearchQuery,
        per_root: bool,
        admit: impl Fn(&AiCapabilityIndexEntry) -> bool,
    ) -> Result<AiCapabilityIndexSetSearchResult, AiError> {
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_indexes.current_index_set(run)?;
        let mut ranked = if per_root {
            indexes.ranked_operation_matches(query)?
        } else {
            indexes.ranked_matches(query)?
        };
        ranked.retain(|candidate| admit(candidate.entry()));
        // One policy batch decides every match together with the entries it
        // depends on: an entity entry's grouped roots follow it, and in
        // per-root ranking a root's entity entry precedes its first root.
        let mut batch = Vec::new();
        let mut slots = Vec::with_capacity(ranked.len());
        let mut entity_slots = BTreeMap::<AiToolId, usize>::new();
        for candidate in &ranked {
            let entity_at = if per_root {
                candidate.entity().map(|entity| {
                    *entity_slots
                        .entry(entity.entry().id.clone())
                        .or_insert_with(|| {
                            batch.push(entity);
                            batch.len() - 1
                        })
                })
            } else {
                None
            };
            batch.push(*candidate);
            let at = batch.len() - 1;
            let mut roots = Vec::new();
            if !per_root {
                for root in candidate.operations() {
                    batch.push(root);
                    roots.push(batch.len() - 1);
                }
            }
            slots.push((at, roots, entity_at));
        }
        if self
            .maximum_discovery_authorizations
            .is_some_and(|maximum| batch.len() > maximum)
        {
            return Err(AiError::InvalidInput(
                AI_CAPABILITY_DISCOVERY_TOO_BROAD.to_owned(),
            ));
        }
        let decisions = self
            .authority
            .authorize_discovery(&principal, &batch, run)
            .await?;
        if decisions.len() != batch.len()
            || batch
                .iter()
                .zip(&decisions)
                .any(|(candidate, decision)| decision.capability_id != candidate.entry().id)
        {
            return Err(AiError::Forbidden);
        }
        // An entity is kept only with its admitted roots, and a root only
        // with its admitted entity. Nothing of a denied root is returned.
        let mut kept = Vec::with_capacity(slots.len());
        for (at, roots, entity_at) in slots {
            if !decisions[at].allowed || entity_at.is_some_and(|entity| !decisions[entity].allowed)
            {
                continue;
            }
            let admitted = roots
                .iter()
                .filter(|root| decisions[**root].allowed)
                .map(|root| batch[*root].entry().id.clone())
                .collect::<BTreeSet<_>>();
            if batch[at].entry().kind == AiCapabilityKind::GeneratedEntity && admitted.is_empty() {
                continue;
            }
            kept.push((batch[at], admitted));
        }
        // Rank again on each entity's own metadata and its admitted roots,
        // so a denied root's text decides neither whether nor where its
        // entity appears. Per-root ranks depend on the root alone already.
        let order = if per_root {
            (0..kept.len()).collect::<Vec<_>>()
        } else {
            indexes.rank_admitted(query, &kept)?
        };
        let candidates = order
            .into_iter()
            .take(usize::from(query.maximum_results))
            .map(|position| {
                let (candidate, admitted) = &kept[position];
                candidate.admitted_candidate(admitted)
            })
            .collect();
        Ok(AiCapabilityIndexSetSearchResult {
            index_set_fingerprint: indexes.fingerprint().to_owned(),
            candidates,
        })
    }

    /// Loads one exact candidate after fresh principal, current-index, target,
    /// schema, semantic, kind, provider, session, and policy verification.
    ///
    /// # Errors
    ///
    /// Fails closed for revocation, drift, substitution, expiry, or a denied
    /// current host decision.
    pub async fn load(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        search: &AiCapabilityIndexSetSearchResult,
        capability_id: &AiToolId,
    ) -> Result<AiLoadedCapabilityBinding, AiError> {
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_indexes.current_index_set(run)?;
        verify_search_binding(&indexes, search)?;
        let candidate = search
            .candidates
            .iter()
            .find(|candidate| &candidate.id == capability_id)
            .ok_or(AiError::Forbidden)?;
        let (index, entry) = indexes.entry(capability_id).ok_or(AiError::Forbidden)?;
        if candidate.kind != entry.kind
            || candidate.capability_fingerprint != entry.capability_fingerprint
            || candidate.entry_fingerprint != entry.fingerprint
        {
            return Err(AiError::Forbidden);
        }
        let decision = self
            .authority
            .authorize(&principal, index, entry, run)
            .await?;
        if !decision.allowed || !valid_binding_value(&decision.policy_fingerprint) {
            return Err(AiError::Forbidden);
        }
        // A root an entity groups is loadable only while host policy also
        // admits its entity, as at discovery.
        let entity_policy_fingerprint = match index.entity_entry_of(&entry.id) {
            Some(entity) => {
                let entity_decision = self
                    .authority
                    .authorize(&principal, index, entity, run)
                    .await?;
                if !entity_decision.allowed
                    || !valid_binding_value(&entity_decision.policy_fingerprint)
                {
                    return Err(AiError::Forbidden);
                }
                Some(entity_decision.policy_fingerprint)
            }
            None => None,
        };
        // Each operation of an entity capability is its own root entry, and
        // host policy decides each one. Only admitted operations are loaded.
        let mut operations = Vec::new();
        if entry.kind == AiCapabilityKind::GeneratedEntity {
            for member in &entry.operations {
                let root = index
                    .entry(&member.capability_id)
                    .ok_or(AiError::Forbidden)?;
                let member_decision = self
                    .authority
                    .authorize(&principal, index, root, run)
                    .await?;
                if member_decision.allowed
                    && valid_binding_value(&member_decision.policy_fingerprint)
                {
                    operations.push(AiLoadedCapabilityOperation {
                        operation_name: member.operation_name.clone(),
                        capability_id: root.id.clone(),
                        capability_fingerprint: root.capability_fingerprint.clone(),
                        entry_fingerprint: root.fingerprint.clone(),
                        policy_fingerprint: member_decision.policy_fingerprint,
                    });
                }
            }
            if operations.is_empty() {
                return Err(AiError::Forbidden);
            }
        }
        Ok(AiLoadedCapabilityBinding {
            operations,
            entity_policy_fingerprint,
            nonce: Uuid::new_v4(),
            principal_reference_fingerprint: principal_reference_fingerprint(principal.reference()),
            capability_id: entry.id.clone(),
            capability_kind: entry.kind,
            capability_fingerprint: entry.capability_fingerprint.clone(),
            entry_fingerprint: entry.fingerprint.clone(),
            index_set_fingerprint: indexes.fingerprint().to_owned(),
            index_fingerprint: index.fingerprint().to_owned(),
            schema_fingerprint: index.schema_fingerprint().to_owned(),
            semantic_catalogue_fingerprint: index.semantic_catalogue_fingerprint().to_owned(),
            target_policy_fingerprint: index.target_policy_fingerprint().to_owned(),
            policy_fingerprint: decision.policy_fingerprint,
            session_id: run.session_id,
            run_id: run.run_id,
            attempt_id: run.attempt_id,
            lease_generation: run.lease_generation,
            provider_kind: run.provider_kind.clone(),
            provider_session_fingerprint: run.provider_session_fingerprint.clone(),
            expires_at: self.clock.now() + self.loaded_ttl,
        })
    }

    /// Revalidates a loaded handle immediately before ordinary broker
    /// execution. Permission removal after discovery or loading takes effect.
    ///
    /// # Errors
    ///
    /// Fails closed with [`AiError::Forbidden`] on expiry, revocation, or any
    /// cross-run/provider/principal substitution. Drift of the capability,
    /// entry, index, schema, catalogue, target-policy or host-policy
    /// fingerprint since the handle was loaded also fails closed, with
    /// [`AiError::InvalidInput`] carrying [`AI_CAPABILITY_STALE`]: nothing
    /// executes and the caller must describe the capability again. Drift is
    /// checked only after the handle is proven to belong to this principal
    /// and run, and a current denial is never reported as drift when the
    /// fingerprints are unchanged.
    pub async fn authorize_execution(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
    ) -> Result<(), AiError> {
        self.authorize_loaded(principal_reference, run, loaded)
            .await
            .map(|_| ())
    }

    async fn authorize_loaded(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
    ) -> Result<(ResolvedPrincipal, Arc<AiCapabilityIndexSet>), AiError> {
        if principal_reference_fingerprint(principal_reference)
            != loaded.principal_reference_fingerprint
            || self.clock.now() > loaded.expires_at
            || loaded.session_id != run.session_id
            || loaded.run_id != run.run_id
            || loaded.attempt_id != run.attempt_id
            || run.lease_generation < loaded.lease_generation
            || loaded.provider_kind != run.provider_kind
            || loaded.provider_session_fingerprint != run.provider_session_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_indexes.current_index_set(run)?;
        {
            let (index, entry) = indexes
                .entry(&loaded.capability_id)
                .ok_or_else(stale_capability)?;
            if loaded.capability_kind != entry.kind {
                return Err(AiError::Forbidden);
            }
            if loaded.capability_fingerprint != entry.capability_fingerprint
                || loaded.entry_fingerprint != entry.fingerprint
                || loaded.index_set_fingerprint != indexes.fingerprint()
                || loaded.index_fingerprint != index.fingerprint()
                || loaded.schema_fingerprint != index.schema_fingerprint()
                || loaded.semantic_catalogue_fingerprint != index.semantic_catalogue_fingerprint()
                || loaded.target_policy_fingerprint != index.target_policy_fingerprint()
            {
                return Err(stale_capability());
            }
            let decision = self
                .authority
                .authorize(&principal, index, entry, run)
                .await?;
            if !decision.allowed {
                return Err(AiError::Forbidden);
            }
            if decision.policy_fingerprint != loaded.policy_fingerprint {
                return Err(stale_capability());
            }
            // A grouped root also needs its entity admitted, with the policy
            // fingerprint recorded at load.
            match (
                index.entity_entry_of(&entry.id),
                &loaded.entity_policy_fingerprint,
            ) {
                (None, None) => {}
                (Some(entity), Some(recorded)) => {
                    let entity_decision = self
                        .authority
                        .authorize(&principal, index, entity, run)
                        .await?;
                    if !entity_decision.allowed {
                        return Err(AiError::Forbidden);
                    }
                    if &entity_decision.policy_fingerprint != recorded {
                        return Err(stale_capability());
                    }
                }
                _ => return Err(stale_capability()),
            }
        }
        Ok((principal, indexes))
    }

    /// Resolves and authorizes the root one broker call addresses.
    ///
    /// An entity capability needs `operation` unless exactly one of its
    /// operations was loaded; any other capability has one operation, its
    /// own, and `operation` may only name it. The entity is authorized as a
    /// whole and then the chosen root entry again, with its own fingerprints
    /// and host policy, so the root is never reached on the entity's
    /// decision alone.
    pub(super) async fn authorize_loaded_operation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
        operation: Option<&str>,
    ) -> Result<LoadedTarget, AiError> {
        let selected = if loaded.capability_kind == AiCapabilityKind::GeneratedEntity {
            let selected = match operation {
                Some(name) => loaded
                    .operations
                    .iter()
                    .find(|candidate| candidate.operation_name == name),
                None if loaded.operations.len() == 1 => loaded.operations.first(),
                None => None,
            };
            Some(selected.ok_or_else(invalid_operation)?)
        } else {
            None
        };
        let (principal, indexes) = self
            .authorize_loaded(principal_reference, run, loaded)
            .await?;
        let (index, entry) = indexes
            .entry(&loaded.capability_id)
            .ok_or_else(stale_capability)?;
        let Some(selected) = selected else {
            if operation.is_some_and(|name| name != entry.operation_name) {
                return Err(invalid_operation());
            }
            return Ok(LoadedTarget {
                capability_id: loaded.capability_id.clone(),
                capability_kind: loaded.capability_kind,
                capability_fingerprint: loaded.capability_fingerprint.clone(),
                operation_name: entry.operation_name.clone(),
            });
        };
        let root = index
            .operation_entry(&loaded.capability_id, &selected.operation_name)
            .ok_or_else(stale_capability)?;
        if root.id != selected.capability_id
            || root.kind != AiCapabilityKind::GeneratedQuery
            || root.capability_fingerprint != selected.capability_fingerprint
            || root.fingerprint != selected.entry_fingerprint
        {
            return Err(stale_capability());
        }
        let decision = self
            .authority
            .authorize(&principal, index, root, run)
            .await?;
        if !decision.allowed {
            return Err(AiError::Forbidden);
        }
        if decision.policy_fingerprint != selected.policy_fingerprint {
            return Err(stale_capability());
        }
        Ok(LoadedTarget {
            capability_id: root.id.clone(),
            capability_kind: root.kind,
            capability_fingerprint: root.capability_fingerprint.clone(),
            operation_name: root.operation_name.clone(),
        })
    }

    async fn rehydrate(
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
