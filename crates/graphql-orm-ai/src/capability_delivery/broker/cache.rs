//! Bounded process-local discovery candidate caching across runs.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use agql_auth::PrincipalReference;
use time::{Duration, OffsetDateTime};

use crate::{AiCapabilityIndexSetSearchResult, AiError, AiSessionId, AiToolId};

use super::super::binding::{AiCapabilityRunBinding, discovery_reference_fingerprint};
use super::service::AiCapabilityDiscoveryBroker;

#[derive(Clone)]
struct CachedCapabilityDiscovery {
    principal_fingerprint: String,
    session_id: AiSessionId,
    search: AiCapabilityIndexSetSearchResult,
    expires_at: OffsetDateTime,
}

#[derive(Clone)]
pub(in crate::capability_delivery) struct CapabilityDiscoveryCache {
    entries: Arc<Mutex<VecDeque<CachedCapabilityDiscovery>>>,
    ttl: Duration,
    maximum_searches: usize,
}

impl AiCapabilityDiscoveryBroker {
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

    pub(in crate::capability_delivery) fn cache_discovery(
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

    pub(in crate::capability_delivery) fn cached_discovery(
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
}
