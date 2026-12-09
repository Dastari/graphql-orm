//! Capability discovery ranking and batch policy authorization.

use std::collections::{BTreeMap, BTreeSet};

use agql_auth::PrincipalReference;

#[cfg(doc)]
use crate::AiCapabilityIndexSet;
use crate::{
    AiCapabilityIndexEntry, AiCapabilityIndexSetSearchResult, AiCapabilityKind,
    AiCapabilitySearchQuery, AiError, AiToolId,
};

use super::super::authority::AI_CAPABILITY_DISCOVERY_TOO_BROAD;
#[cfg(doc)]
use super::super::authority::AiCapabilityAuthorityPolicy;
use super::super::binding::AiCapabilityRunBinding;
use super::service::AiCapabilityDiscoveryBroker;

impl AiCapabilityDiscoveryBroker {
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
    pub(in crate::capability_delivery) async fn search_admitted(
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
}
