//! Frozen broker capability description dispatch (`graphql.capabilities.describe`).

use agql_auth::PrincipalReference;

use crate::{AiCapabilityKind, AiError, AiToolId};

use super::super::arguments::{
    BrokerDescribeArguments, malformed_broker_arguments, stale_capability, stale_selection,
};
use super::super::binding::{AiCapabilityRunBinding, verify_search_binding};
use super::super::broker::AiCapabilityDiscoveryBroker;
use super::super::contracts::{
    AiCapabilityDescribedOperation, AiCapabilityDescription, planning_contract,
};
use super::super::session::AiCapabilityBrokerSession;
#[cfg(doc)]
use super::super::{AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.describe` call.
    ///
    /// The candidate must come from discovery retained for this run or, when
    /// enabled, the unexpired cache for this principal and AI session. Its
    /// fingerprint must still match. An unknown identifier and an identifier
    /// never returned to this run by discovery are both reported as one
    /// bounded retryable [`AI_CAPABILITY_SELECTION_STALE`], so describe cannot
    /// be used to probe for capabilities the current principal cannot see.
    /// A candidate this run does hold whose index set has since changed is
    /// reported as the distinct retryable [`AI_CAPABILITY_STALE`], telling the
    /// model to discover and describe again.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, an unheld
    /// selection ([`AI_CAPABILITY_SELECTION_STALE`]) or a drifted one
    /// ([`AI_CAPABILITY_STALE`]), and [`AiError::Forbidden`] when current host
    /// policy no longer permits the exact candidate.
    pub async fn dispatch_describe(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityDescription, AiError> {
        let parsed: BrokerDescribeArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.candidate_fingerprint) {
            return Err(malformed_broker_arguments());
        }
        let capability_id = AiToolId::parse(parsed.capability_id).map_err(|_| stale_selection())?;
        let search = session
            .candidate_search(&capability_id, &parsed.candidate_fingerprint)
            .or_else(|| {
                self.cached_discovery(
                    principal_reference,
                    run,
                    &capability_id,
                    &parsed.candidate_fingerprint,
                )
            })
            .ok_or_else(stale_selection)?;
        let indexes = self.current_indexes.current_index_set(run)?;
        // The run holds this exact candidate, so reporting catalogue drift
        // discloses nothing the principal was not already shown.
        verify_search_binding(&indexes, &search).map_err(|_| stale_capability())?;
        let (_, entry) = indexes.entry(&capability_id).ok_or_else(stale_capability)?;
        // A static tool is loadable only while this run brokers its exact
        // fingerprint. A cached discovery from a run that did, or any other
        // capability family, is the same stale selection as an unknown ID.
        if !matches!(
            entry.kind,
            AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery
        ) && !session.brokers_static_entry(entry)
        {
            return Err(stale_selection());
        }
        let loaded = self
            .load(principal_reference, run, &search, &capability_id)
            .await?;
        let loaded_reference = loaded.audit_reference();
        let expires_in_seconds = (loaded.expires_at - self.clock.now())
            .whole_seconds()
            .max(0);
        let contract = planning_contract(entry, &loaded, &loaded_reference, expires_in_seconds);
        let operations = if loaded.capability_kind == AiCapabilityKind::GeneratedEntity {
            loaded
                .operations
                .iter()
                .map(|operation| AiCapabilityDescribedOperation {
                    operation_name: operation.operation_name.clone(),
                    capability_id: operation.capability_id.clone(),
                    capability_kind: AiCapabilityKind::GeneratedQuery,
                    capability_fingerprint: operation.capability_fingerprint.clone(),
                })
                .collect()
        } else {
            vec![AiCapabilityDescribedOperation {
                operation_name: entry.operation_name.clone(),
                capability_id: loaded.capability_id.clone(),
                capability_kind: loaded.capability_kind,
                capability_fingerprint: loaded.capability_fingerprint.clone(),
            }]
        };
        let description = AiCapabilityDescription {
            loaded_reference: loaded_reference.clone(),
            capability_id: loaded.capability_id.clone(),
            capability_kind: loaded.capability_kind,
            capability_fingerprint: loaded.capability_fingerprint.clone(),
            operations,
            contract,
        };
        session.record_loaded(loaded_reference, loaded);
        Ok(description)
    }
}
