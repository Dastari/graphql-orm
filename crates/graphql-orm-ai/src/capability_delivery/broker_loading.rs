//! Capability load, execution authorization and loaded-binding checks.

use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::{PrincipalReference, ResolvedPrincipal};
use serde_json::json;
use uuid::Uuid;

use super::broker::AiCapabilityDiscoveryBroker;
use super::fingerprints::{
    hash_json, principal_reference_fingerprint, valid_binding_value, visible_fingerprint,
};
use super::loaded_binding::{
    AiLoadedCapabilityBinding, AiLoadedCapabilityOperation, LoadedOperationSnapshot, LoadedTarget,
};
use super::refusals::{invalid_operation, stale_capability, stale_selection};
use super::session::AiCapabilityBrokerSession;
use super::session_binding::AiCapabilityRunBinding;
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet,
    AiCapabilityIndexSetSearchResult, AiCapabilityKind, AiError, AiToolId,
};

impl AiCapabilityDiscoveryBroker {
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
        let indexes = self.current_index_set(run)?;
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
        self.load_entry(&principal, run, &indexes, index, entry)
            .await
    }

    /// Loads the current `entry` of `indexes` for `principal` after fresh
    /// host policy for the entry, its entity and each grouped root. The
    /// caller has already proven that the run holds the selection.
    pub(super) async fn load_entry(
        &self,
        principal: &ResolvedPrincipal,
        run: &AiCapabilityRunBinding,
        indexes: &AiCapabilityIndexSet,
        index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
    ) -> Result<AiLoadedCapabilityBinding, AiError> {
        let decision = self
            .authority
            .authorize(principal, index, entry, run)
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
                    .authorize(principal, index, entity, run)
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
                    .authorize(principal, index, root, run)
                    .await?;
                if member_decision.allowed
                    && valid_binding_value(&member_decision.policy_fingerprint)
                {
                    operations.push(AiLoadedCapabilityOperation {
                        operation_name: member.operation_name.clone(),
                        capability_id: root.id.clone(),
                        capability_fingerprint: root.capability_fingerprint.clone(),
                    });
                }
            }
            if operations.is_empty() {
                return Err(AiError::Forbidden);
            }
        }
        let nonce = Uuid::new_v4();
        let admitted = operations
            .iter()
            .map(|operation| operation.capability_id.clone())
            .collect::<BTreeSet<_>>();
        Ok(AiLoadedCapabilityBinding {
            reference: hash_json(&json!({
                "version": 2,
                "nonce": nonce,
                "capability": entry.id,
                "run": run.run_id,
                "attempt": run.attempt_id,
            })),
            visible_fingerprint: visible_fingerprint(entry, &admitted),
            operations,
            described_roots_only: false,
            entity_policy_fingerprint,
            nonce,
            principal_reference_fingerprint: principal_reference_fingerprint(principal.reference()),
            capability_id: entry.id.clone(),
            capability_kind: entry.kind,
            capability_fingerprint: entry.capability_fingerprint.clone(),
            approval: entry.approval,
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
    /// [`AiError::InvalidInput`] carrying [`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE): nothing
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
        self.verify_loaded_fence(principal_reference, run, loaded)?;
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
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

    /// Proves that `loaded` belongs to this principal reference and run and
    /// has not expired.
    fn verify_loaded_fence(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        loaded: &AiLoadedCapabilityBinding,
    ) -> Result<(), AiError> {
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
        Ok(())
    }

    /// Read the index for every well-formed reference, including unknown
    /// references, before looking up session state. No hidden reference can
    /// cause an extra call to a host index or principal source.
    pub(super) fn loaded_operation_snapshot(
        &self,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        reference: &str,
    ) -> Result<LoadedOperationSnapshot, AiError> {
        let indexes = self.current_index_set(run).map_err(|_| stale_selection())?;
        let loaded = session
            .loaded(reference)
            .filter(|loaded| {
                self.clock.now() <= loaded.expires_at && session.reaches_loaded_kind(loaded)
            })
            .ok_or_else(stale_selection)?;
        Ok(LoadedOperationSnapshot { indexes, loaded })
    }

    /// Resolves and authorizes the root one broker call addresses.
    ///
    /// An entity capability needs `operation` unless exactly one of its
    /// operations was loaded; any other capability has one operation, its
    /// own, and `operation` may only name it.
    ///
    /// Every call, whether or not anything has changed, loads the capability
    /// again from the current index under current policy: the entry, its
    /// entity and each grouped root are authorized, so the chosen root is
    /// never reached on the entity's decision alone. A denied entry, entity
    /// or chosen root is [`AiError::Forbidden`]. Then what this principal is
    /// now shown ([`visible_fingerprint`], including every admitted sibling
    /// root) must equal what it was shown at load, or the call is
    /// [`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE). The outcome therefore depends only on what the
    /// principal can see, never on whether state hidden from it drifted. The
    /// session's binding is replaced by the current one, under the same
    /// `loadedReference` and expiry, and the call proceeds against the exact
    /// current capability.
    pub(super) async fn authorize_loaded_operation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        snapshot: &LoadedOperationSnapshot,
        operation: Option<&str>,
    ) -> Result<LoadedTarget, AiError> {
        let (target, current) = self
            .prepare_loaded_operation(principal_reference, run, session, snapshot, operation)
            .await?;
        session.replace_loaded(current);
        Ok(target)
    }

    pub(super) async fn prepare_loaded_operation(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        snapshot: &LoadedOperationSnapshot,
        operation: Option<&str>,
    ) -> Result<(LoadedTarget, AiLoadedCapabilityBinding), AiError> {
        let LoadedOperationSnapshot { indexes, loaded } = snapshot;
        let (index, entry) = indexes
            .entry(&loaded.capability_id)
            .ok_or_else(stale_selection)?;
        if !session.brokers_entry(index, entry) {
            return Err(stale_selection());
        }
        self.verify_loaded_fence(principal_reference, run, loaded)?;
        if entry.kind != loaded.capability_kind {
            return Err(AiError::Forbidden);
        }
        let principal = self.rehydrate(principal_reference).await?;
        let mut current = self
            .load_entry(&principal, run, indexes, index, entry)
            .await?;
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
        let target = match selected {
            Some(selected) => {
                // The chosen root itself must still be admitted.
                let admitted = current
                    .operations
                    .iter()
                    .find(|candidate| candidate.operation_name == selected.operation_name)
                    .ok_or(AiError::Forbidden)?;
                let root = index
                    .entry(&admitted.capability_id)
                    .ok_or_else(stale_capability)?;
                if root.id != selected.capability_id
                    || root.kind != AiCapabilityKind::GeneratedQuery
                {
                    return Err(stale_capability());
                }
                LoadedTarget {
                    capability_id: root.id.clone(),
                    capability_kind: root.kind,
                    capability_fingerprint: root.capability_fingerprint.clone(),
                    contract_fingerprint: root.contract_fingerprint.clone(),
                    operation_name: root.operation_name.clone(),
                }
            }
            None => {
                if operation.is_some_and(|name| name != entry.operation_name) {
                    return Err(invalid_operation());
                }
                LoadedTarget {
                    capability_id: entry.id.clone(),
                    capability_kind: entry.kind,
                    capability_fingerprint: entry.capability_fingerprint.clone(),
                    contract_fingerprint: entry.contract_fingerprint.clone(),
                    operation_name: entry.operation_name.clone(),
                }
            }
        };
        if current.visible_fingerprint != loaded.visible_fingerprint {
            return Err(stale_capability());
        }
        // The visibility hash checks the whole admitted entity view. A
        // refresh of an inline description must still hold only its advertised roots.
        if loaded.described_roots_only {
            current.operations.retain(|operation| {
                loaded
                    .operations
                    .iter()
                    .any(|described| described.capability_id == operation.capability_id)
            });
            current.described_roots_only = true;
        }
        current.nonce = loaded.nonce;
        current.reference.clone_from(&loaded.reference);
        current.expires_at = loaded.expires_at;
        Ok((target, current))
    }

    /// Re-runs this broker's own admission of one generated subscription a
    /// durable wait was registered through, for the run that registered it.
    ///
    /// The wait service calls this at every claim, delivery and resumption
    /// of a broker-routed wait, after the run's broker session is gone. It
    /// rehydrates the principal, requires the current index for `run` to
    /// still hold the exact subscription entry (same identity, kind and
    /// capability fingerprint, from an index compiled in process from a
    /// typed subscription catalogue), and requires current host capability
    /// policy to still admit that entry for `run`. It authorizes nothing by
    /// itself.
    ///
    /// # Errors
    ///
    /// Returns [`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE) when the entry was removed, replaced
    /// or lost its in-process proof, [`AiError::Forbidden`] when host policy
    /// no longer admits it, [`AiError::ReauthorizationFailed`] when the
    /// principal is refused, [`AiError::PersistenceFailed`] when the identity
    /// service cannot answer, and propagates an index failure.
    pub(crate) async fn readmit_brokered_subscription(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
    ) -> Result<String, AiError> {
        let principal = self.rehydrate_durable(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        let (index, entry) =
            current_subscription_entry(&indexes, capability_id, capability_fingerprint)?;
        let decision = self
            .authority
            .authorize(&principal, index, entry, run)
            .await?;
        if !decision.allowed || !valid_binding_value(&decision.policy_fingerprint) {
            return Err(AiError::Forbidden);
        }
        // A subscription an entity groups would be admitted only with its
        // entity, as at discovery.
        if let Some(entity) = index.entity_entry_of(&entry.id) {
            let decision = self
                .authority
                .authorize(&principal, index, entity, run)
                .await?;
            if !decision.allowed || !valid_binding_value(&decision.policy_fingerprint) {
                return Err(AiError::Forbidden);
            }
        }
        // Host policy awaited: the entry it admitted must still be current.
        // The index is read again after the last await, so an entry removed
        // or replaced while policy was decided is stale.
        let indexes = self.current_index_set(run)?;
        current_subscription_entry(&indexes, capability_id, capability_fingerprint)?;
        // The index set this admission was finally decided against, so a
        // caller can prove later that it is still current.
        Ok(indexes.fingerprint().to_owned())
    }
}

/// The current index entry of one brokered generated subscription: present,
/// still a subscription with exactly `capability_fingerprint`, and from an
/// index compiled in process from a typed subscription catalogue.
fn current_subscription_entry<'a>(
    indexes: &'a AiCapabilityIndexSet,
    capability_id: &AiToolId,
    capability_fingerprint: &str,
) -> Result<(&'a AiCapabilityIndex, &'a AiCapabilityIndexEntry), AiError> {
    let (index, entry) = indexes.entry(capability_id).ok_or_else(stale_capability)?;
    if entry.kind != AiCapabilityKind::GeneratedSubscription
        || entry.capability_fingerprint != capability_fingerprint
        || !index.subscriptions_checked_against_finished_schema()
    {
        return Err(stale_capability());
    }
    Ok((index, entry))
}

fn verify_search_binding(
    indexes: &AiCapabilityIndexSet,
    search: &AiCapabilityIndexSetSearchResult,
) -> Result<(), AiError> {
    if search.index_set_fingerprint != indexes.fingerprint() {
        return Err(AiError::Forbidden);
    }
    Ok(())
}
