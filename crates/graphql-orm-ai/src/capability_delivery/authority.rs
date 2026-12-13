//! Host discovery and execution policy, and current index sources.

use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use futures::StreamExt;

use super::session_binding::AiCapabilityRunBinding;
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet, AiCapabilityRankedMatch,
    AiError, AiToolId,
};

/// Current host authorization decision for loading/executing one entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityAuthorityDecision {
    /// Whether the current principal may use the exact entry in this run.
    pub allowed: bool,
    /// Safe current policy fingerprint/version bound into the handle.
    pub policy_fingerprint: String,
}

/// Number of per-entry [`AiCapabilityAuthorityPolicy::authorize`] calls the
/// default [`AiCapabilityAuthorityPolicy::authorize_discovery`] keeps in flight.
pub const AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY: usize = 16;

/// Current host discovery decision bound to the exact ranked entry it decides.
///
/// The broker refuses a batch unless decision `i` names the capability of
/// ranked match `i`, so a host cannot attach one entry's decision to another.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityDiscoveryDecision {
    /// Exact capability this decision applies to.
    pub capability_id: AiToolId,
    /// Whether the current principal may see and load the capability.
    pub allowed: bool,
}

impl AiCapabilityDiscoveryDecision {
    /// Binds one decision to the exact ranked match it decides.
    pub fn for_match(candidate: &AiCapabilityRankedMatch<'_>, allowed: bool) -> Self {
        Self {
            capability_id: candidate.entry().id.clone(),
            allowed,
        }
    }
}

/// Fresh host policy applied after principal rehydration for every load and
/// again for every execution.
///
/// A denial is `Ok` with `allowed: false`. Return `Err` only when policy
/// cannot be evaluated, for example an unavailable store. Discovery fails the
/// whole search on any `Err`, so returning `Err(Forbidden)` for an entry the
/// principal may not see turns search success into a signal that a hidden
/// entry matched the query.
#[async_trait]
pub trait AiCapabilityAuthorityPolicy: Send + Sync {
    /// Applies current scope, classification, capability-kind, provider,
    /// session, and target policy.
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        owning_index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
        run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError>;

    /// Applies current policy to every ranked discovery match of one search.
    ///
    /// The broker passes every entry that matches the query, in rank order and
    /// before the query's result ceiling, and truncates only after this
    /// returns. Each [`AiCapabilityKind::GeneratedEntity`](crate::AiCapabilityKind::GeneratedEntity) match is followed
    /// by the [`AiCapabilityKind::GeneratedQuery`](crate::AiCapabilityKind::GeneratedQuery) entries of the roots it
    /// groups; the broker returns the entity only with the roots this batch
    /// admits, lists only those roots, and ranks it on its own metadata and
    /// those roots alone. In per-root (client-deferred) discovery, the entity
    /// entry of a grouped root precedes that root's first match, and the root
    /// is returned only when both are admitted. A restricted principal therefore receives its permitted
    /// candidates even when unpermitted entries rank above them. When every
    /// policy call succeeds, the amount of policy work depends on the query
    /// and catalogue, never on which candidates the principal may use.
    ///
    /// One search can therefore evaluate up to the index set's
    /// `maximum_entries` matches (16,384 by default), plus the grouped roots
    /// of each matching entity. Bound it with
    /// [`AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`](super::AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations).
    ///
    /// The result must hold exactly one decision per match, in the same order,
    /// and decision `i` must carry the `capability_id` of `matches[i]`; build
    /// each with [`AiCapabilityDiscoveryDecision::for_match`]. The broker
    /// refuses a missing, extra, duplicated or reordered decision with
    /// [`AiError::Forbidden`] and returns no candidates.
    ///
    /// The default calls [`Self::authorize`] for each match, keeping up to
    /// [`AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY`] calls in flight on
    /// the calling task, and stops at the first error. Override it to decide
    /// the batch from one current lookup. An override must apply the same
    /// current decision [`Self::authorize`] would and must not cache an
    /// authority decision across searches.
    ///
    /// # Errors
    ///
    /// Returns the first policy failure. A denial is not a failure: report it
    /// as `allowed: false`, because any `Err` fails the whole search and so
    /// reveals that the failing entry matched.
    async fn authorize_discovery(
        &self,
        principal: &ResolvedPrincipal,
        matches: &[AiCapabilityRankedMatch<'_>],
        run: &AiCapabilityRunBinding,
    ) -> Result<Vec<AiCapabilityDiscoveryDecision>, AiError> {
        let mut pending = futures::stream::FuturesOrdered::new();
        let mut remaining = matches.iter();
        let mut decisions = Vec::with_capacity(matches.len());
        loop {
            while pending.len() < AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY {
                let Some(candidate) = remaining.next() else {
                    break;
                };
                pending.push_back(self.authorize(
                    principal,
                    candidate.index(),
                    candidate.entry(),
                    run,
                ));
            }
            let Some(decision) = pending.next().await else {
                break;
            };
            let candidate = &matches[decisions.len()];
            decisions.push(AiCapabilityDiscoveryDecision::for_match(
                candidate,
                decision?.allowed,
            ));
        }
        Ok(decisions)
    }
}

/// Supplies the current exact index. Implementations may cache immutable
/// catalogue data but must never cache an authority decision.
pub trait AiCurrentCapabilityIndex: Send + Sync {
    /// Returns the current complete index for one logical run target.
    fn current_index(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndex>, AiError>;
}

/// A host-owned, monotonically increasing version of everything that can
/// revoke a brokered capability: host capability policy and the broker's
/// current index.
///
/// Publish each revoking policy or index change together with a strictly
/// larger version, for example by updating both under the same lock. If
/// publication spans separate writes, return `None` throughout the update,
/// then publish a larger version once the new state is visible. Readers of
/// policy and index must observe updates in the same order as this version.
/// Never reuse a version.
///
/// Reads are synchronous. Admission still checks current policy and index
/// for each wait. See
/// [`crate::OrmAiSubscriptionWaitService::admit_subscription_results`].
pub trait AiCapabilityRevocationVersion: Send + Sync {
    /// The stable current version, or `None` while a change is in progress.
    fn current_version(&self) -> Option<u64>;
}

/// Supplies the current canonical set of independently compiled indexes.
///
/// Implementations may cache immutable catalogue data but must never cache an
/// authority decision. Every capability ID in the returned set has one exact
/// owning logical target. A single-index source automatically implements this
/// contract for backward-compatible consumers.
pub trait AiCurrentCapabilityIndexSet: Send + Sync {
    /// Returns the complete current multi-target index set for one run.
    fn current_index_set(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError>;
}

impl<T> AiCurrentCapabilityIndexSet for T
where
    T: AiCurrentCapabilityIndex + ?Sized,
{
    fn current_index_set(
        &self,
        run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError> {
        let index = self.current_index(run)?;
        Ok(Arc::new(AiCapabilityIndexSet::compile([index])?))
    }
}
