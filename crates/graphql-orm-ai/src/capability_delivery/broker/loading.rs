//! Candidate loading and short-lived loaded capability binding issuance.

use agql_auth::PrincipalReference;
use uuid::Uuid;

use crate::{AiCapabilityIndexSetSearchResult, AiCapabilityKind, AiError, AiToolId};

use super::super::binding::{
    AiCapabilityRunBinding, AiLoadedCapabilityBinding, AiLoadedCapabilityOperation,
    principal_reference_fingerprint, valid_binding_value, verify_search_binding,
};
use super::service::AiCapabilityDiscoveryBroker;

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
}
