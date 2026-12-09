//! Fresh execution revalidation and loaded operation resolution.

use std::sync::Arc;

use agql_auth::{PrincipalReference, ResolvedPrincipal};

use crate::{AiCapabilityIndexSet, AiCapabilityKind, AiError};

#[cfg(doc)]
use super::super::AI_CAPABILITY_STALE;
use super::super::arguments::{invalid_operation, stale_capability};
use super::super::binding::{
    AiCapabilityRunBinding, AiLoadedCapabilityBinding, LoadedTarget,
    principal_reference_fingerprint,
};
use super::service::AiCapabilityDiscoveryBroker;

impl AiCapabilityDiscoveryBroker {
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
    pub(in crate::capability_delivery) async fn authorize_loaded_operation(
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
}
