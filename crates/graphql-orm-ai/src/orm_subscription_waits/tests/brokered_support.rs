//! Test doubles for the fixed capability broker, shared by every database lane.
//!
//! The durable subscription-wait fixture routes brokered waits through these
//! doubles on every backend; the SQLite-only behavioural tests that drive them
//! live in `brokered.rs`.
use super::*;
use crate::{AiCapabilityIndex, AiCapabilityIndexLimits, AiCapabilityRunBinding};

/// The broker's current index: the fixture's in-process subscription index,
/// replaceable so a test can remove the entry under a parked wait.
pub(super) struct WaitCurrentIndex(pub(super) std::sync::RwLock<Arc<AiCapabilityIndex>>);

impl WaitCurrentIndex {
    pub(super) fn compiled(
        target_id: &crate::GraphqlExecutionTargetId,
        semantics: &GraphqlSemanticCatalog,
        catalog: &crate::AiGraphqlSubscriptionCapabilityCatalog,
    ) -> Self {
        Self(std::sync::RwLock::new(Arc::new(Self::index(
            target_id, semantics, catalog, true,
        ))))
    }

    pub(super) fn index(
        target_id: &crate::GraphqlExecutionTargetId,
        semantics: &GraphqlSemanticCatalog,
        catalog: &crate::AiGraphqlSubscriptionCapabilityCatalog,
        with_subscriptions: bool,
    ) -> AiCapabilityIndex {
        let index = AiCapabilityIndex::compile(
            target_id.clone(),
            catalog.finished_schema_fingerprint(),
            semantics,
            None,
            None,
            with_subscriptions.then_some(catalog),
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .expect("subscription capability index");
        assert_eq!(
            index.subscriptions_checked_against_finished_schema(),
            with_subscriptions
        );
        index
    }

    pub(super) fn current(&self) -> Arc<AiCapabilityIndex> {
        Arc::clone(&self.0.read().expect("index lock"))
    }

    /// Replaces the current index with one that holds no subscription.
    #[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
    pub(super) fn remove_subscriptions(&self, fixture: &WaitFixture) {
        *self.0.write().expect("index lock") = Arc::new(Self::index(
            &fixture.target_id,
            &fixture.semantics,
            &fixture.capability_catalog,
            false,
        ));
    }
}

impl crate::AiCurrentCapabilityIndex for WaitCurrentIndex {
    fn current_index(
        &self,
        _run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndex>, AiError> {
        Ok(self.current())
    }
}

/// Host capability policy that admits every entry while `allowed` holds.
///
/// When `revoke_after_next` is set, the next decision is still the current
/// one, and then the host revokes, bumping the revocation version as its
/// contract requires, before returning the old decision.
pub(super) struct WaitBrokerAuthority {
    pub(super) allowed: Arc<AtomicBool>,
    pub(super) revoke_after_next: Arc<AtomicBool>,
    pub(super) version: Arc<std::sync::atomic::AtomicU64>,
}

#[async_trait]
impl crate::AiCapabilityAuthorityPolicy for WaitBrokerAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        _entry: &crate::AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<crate::AiCapabilityAuthorityDecision, AiError> {
        let allowed = self.allowed.load(Ordering::SeqCst);
        if self.revoke_after_next.swap(false, Ordering::SeqCst) {
            self.allowed.store(false, Ordering::SeqCst);
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        Ok(crate::AiCapabilityAuthorityDecision {
            allowed,
            policy_fingerprint: "wait-broker-policy-v1".to_owned(),
        })
    }
}

/// The host's revocation version: a counter the tests bump with every
/// revocation.
pub(super) struct WaitRevocationVersion(pub(super) Arc<std::sync::atomic::AtomicU64>);

impl crate::AiCapabilityRevocationVersion for WaitRevocationVersion {
    fn current_version(&self) -> Option<u64> {
        Some(self.0.load(Ordering::SeqCst))
    }
}
