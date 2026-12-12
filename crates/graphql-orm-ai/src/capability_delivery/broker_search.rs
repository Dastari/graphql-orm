//! Authorized discovery search and batched policy admission.

use std::collections::{BTreeMap, BTreeSet};

use agql_auth::{PrincipalReference, ResolvedPrincipal};

use super::broker::AiCapabilityDiscoveryBroker;
use super::constants::AI_CAPABILITY_BROWSE_POLICY_BATCH;
use super::fingerprints::visible_fingerprint;
use super::refusals::AI_CAPABILITY_DISCOVERY_TOO_BROAD;
use super::session_binding::AiCapabilityRunBinding;
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSetSearchResult, AiCapabilityKind,
    AiCapabilityRankedMatch, AiCapabilitySearchQuery, AiError, AiToolId,
};

impl AiCapabilityDiscoveryBroker {
    /// Searches current model-safe metadata after rehydrating the principal
    /// and applying current host policy to every candidate.
    ///
    /// Policy runs over the complete ranking through
    /// [`AiCapabilityAuthorityPolicy::authorize_discovery`](super::AiCapabilityAuthorityPolicy::authorize_discovery) and the result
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
        self.search_admitted(principal_reference, run, query, false, |_, _| true)
            .await
            .map(|(result, _)| result)
    }

    /// [`Self::search`] over the entries `admit` accepts. An entry `admit`
    /// refuses is removed before the authorization bound and before host
    /// policy, exactly as if the index did not hold it. With `per_root`, an
    /// entity entry is replaced by the root entries it groups
    /// ([`AiCapabilityIndexSet::ranked_operation_matches`](crate::AiCapabilityIndexSet::ranked_operation_matches)).
    pub(super) async fn search_admitted(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        query: &AiCapabilitySearchQuery,
        per_root: bool,
        admit: impl Fn(&AiCapabilityIndex, &AiCapabilityIndexEntry) -> bool,
    ) -> Result<(AiCapabilityIndexSetSearchResult, Vec<String>), AiError> {
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        let mut ranked = if per_root {
            indexes.ranked_operation_matches(query)?
        } else {
            indexes.ranked_matches(query)?
        };
        ranked.retain(|candidate| admit(candidate.index(), candidate.entry()));
        let kept = Box::pin(self.admit_ranked(&principal, run, &ranked, per_root)).await?;
        // Admission preserves the initial order. Whole-entry removals
        // affect neither other entries' fixed scores nor their ID ties.
        // Only a retained entity with a denied root can change its match
        // or rank. Per-root ranks already depend on the root alone.
        let needs_rerank = !per_root
            && kept.iter().any(|(candidate, admitted)| {
                candidate
                    .entry()
                    .operations
                    .iter()
                    .any(|member| !admitted.contains(&member.capability_id))
            });
        let order = if needs_rerank {
            indexes.rank_admitted(query, &kept)?
        } else {
            (0..kept.len()).collect::<Vec<_>>()
        };
        let (candidates, visible) = order
            .into_iter()
            .take(usize::from(query.maximum_results))
            .map(|position| {
                let (candidate, admitted) = &kept[position];
                (
                    candidate.admitted_candidate(admitted),
                    visible_fingerprint(candidate.entry(), admitted),
                )
            })
            .unzip();
        Ok((
            AiCapabilityIndexSetSearchResult {
                index_set_fingerprint: indexes.fingerprint().to_owned(),
                candidates,
            },
            visible,
        ))
    }

    /// Applies host policy to every ranked match, in rank order, in batches
    /// of at most [`AI_CAPABILITY_BROWSE_POLICY_BATCH`] decisions, or the
    /// host's [`Self::with_maximum_discovery_authorizations`] when it is
    /// lower. An entity whose grouped roots exceed a batch is decided alone,
    /// split across policy calls, before it is admitted.
    ///
    /// The configured authorization ceiling applies to the authorized view
    /// alone: the admitted matches with their admitted grouped roots (and,
    /// per root, their admitted entities). Denied matches never count
    /// towards it, so whether a query is refused as
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`] depends only on what the
    /// principal may see. Hidden matches change how much policy work is
    /// done, never the response.
    async fn admit_ranked<'a>(
        &self,
        principal: &ResolvedPrincipal,
        run: &AiCapabilityRunBinding,
        ranked: &[AiCapabilityRankedMatch<'a>],
        per_root: bool,
    ) -> Result<Vec<(AiCapabilityRankedMatch<'a>, BTreeSet<AiToolId>)>, AiError> {
        let batch_size = self.policy_batch_size();
        let mut kept = Vec::new();
        let mut position = 0;
        while position < ranked.len() {
            let start = position;
            let mut decisions = 0_usize;
            let mut entities = BTreeSet::new();
            while let Some(candidate) = ranked.get(position) {
                let size = 1 + if per_root {
                    candidate.entity().map_or(0, |entity| {
                        usize::from(!entities.contains(&entity.entry().id))
                    })
                } else {
                    candidate.entry().operations.len()
                };
                if position > start && decisions + size > batch_size {
                    break;
                }
                if per_root && let Some(entity) = candidate.entity() {
                    entities.insert(entity.entry().id.clone());
                }
                decisions += size;
                position += 1;
            }
            kept.extend(
                Box::pin(self.admit_matches(
                    principal,
                    run,
                    &ranked[start..position],
                    per_root,
                    decisions,
                ))
                .await?,
            );
            if self
                .maximum_discovery_authorizations
                .is_some_and(|maximum| authorized_view_size(&kept, per_root) > maximum)
            {
                return Err(AiError::InvalidInput(
                    AI_CAPABILITY_DISCOVERY_TOO_BROAD.to_owned(),
                ));
            }
        }
        Ok(kept)
    }

    /// Most decisions one host policy call receives: at most
    /// [`AI_CAPABILITY_BROWSE_POLICY_BATCH`], or the host's
    /// [`Self::with_maximum_discovery_authorizations`] when it is lower.
    pub(super) fn policy_batch_size(&self) -> usize {
        self.maximum_discovery_authorizations
            .unwrap_or(AI_CAPABILITY_BROWSE_POLICY_BATCH)
            .clamp(1, AI_CAPABILITY_BROWSE_POLICY_BATCH)
    }

    /// Applies host policy to every match, with the entries each depends
    /// on, in calls of at most [`Self::policy_batch_size`] decisions, and
    /// keeps the admitted matches in order, each with the grouped roots
    /// policy admitted.
    ///
    /// The batch size depends only on the matches, never on a decision.
    pub(super) async fn admit_matches<'a>(
        &self,
        principal: &ResolvedPrincipal,
        run: &AiCapabilityRunBinding,
        ranked: &[AiCapabilityRankedMatch<'a>],
        per_root: bool,
        decisions_capacity: usize,
    ) -> Result<Vec<(AiCapabilityRankedMatch<'a>, BTreeSet<AiToolId>)>, AiError> {
        // One policy batch decides every match together with the entries it
        // depends on: an entity entry's grouped roots follow it, and in
        // per-root ranking a root's entity entry precedes its first root.
        let mut batch = Vec::with_capacity(decisions_capacity);
        let mut slots = Vec::with_capacity(ranked.len());
        let mut entity_slots = BTreeMap::<AiToolId, usize>::new();
        for candidate in ranked {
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
            let root_start = batch.len();
            if !per_root {
                batch.extend(candidate.iter_grouped_roots());
            }
            slots.push((at, root_start..batch.len(), entity_at));
        }
        // No policy call decides more than one batch: an entity whose
        // grouped roots exceed it is split across calls, and the decisions
        // are combined before the entity is admitted.
        let mut decisions = Vec::with_capacity(batch.len());
        for part in batch.chunks(self.policy_batch_size()) {
            let decided = self
                .authority
                .authorize_discovery(principal, part, run)
                .await?;
            if decided.len() != part.len()
                || part
                    .iter()
                    .zip(&decided)
                    .any(|(candidate, decision)| decision.capability_id != candidate.entry().id)
            {
                return Err(AiError::Forbidden);
            }
            decisions.extend(decided);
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
                .filter(|root| decisions[*root].allowed)
                .map(|root| batch[root].entry().id.clone())
                .collect::<BTreeSet<_>>();
            if batch[at].entry().kind == AiCapabilityKind::GeneratedEntity && admitted.is_empty() {
                continue;
            }
            kept.push((batch[at], admitted));
        }
        Ok(kept)
    }
}

/// Size of an authorized discovery view: each admitted match with its
/// admitted grouped roots and, per root, each distinct admitted entity.
fn authorized_view_size(
    kept: &[(AiCapabilityRankedMatch<'_>, BTreeSet<AiToolId>)],
    per_root: bool,
) -> usize {
    let entities = if per_root {
        kept.iter()
            .filter_map(|(candidate, _)| candidate.entity().map(|entity| entity.entry().id.clone()))
            .collect::<BTreeSet<_>>()
            .len()
    } else {
        0
    };
    kept.iter()
        .map(|(_, admitted)| 1 + admitted.len())
        .sum::<usize>()
        + entities
}
