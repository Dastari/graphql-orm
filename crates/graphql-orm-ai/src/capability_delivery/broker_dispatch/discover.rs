//! Frozen broker discovery dispatch for fixed-broker and client-deferred modes.

use agql_auth::PrincipalReference;
use serde_json::json;

use crate::{AiCapabilityIndexEntry, AiCapabilityKind, AiCapabilitySearchQuery, AiError};

use super::super::arguments::{BrokerDiscoverArguments, malformed_broker_arguments};
use super::super::binding::AiCapabilityRunBinding;
use super::super::broker::AiCapabilityDiscoveryBroker;
use super::super::contracts::candidate_value;
use super::super::limits::AI_CAPABILITY_BROKER_VERSION;
use super::super::session::AiCapabilityBrokerSession;

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.discover` call.
    ///
    /// The result is bounded authority-neutral generated-query metadata: it contains no
    /// argument schema, GraphQL document, target, resolver, or credential, and
    /// it grants no load or execution authority. Static tools remain exact
    /// bootstrap definitions, while mutations and subscriptions use their
    /// separate approval/wait contracts and cannot enter this broker. Every
    /// returned candidate has already passed current host policy for the
    /// current principal.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed broker arguments and
    /// fails closed on rehydration, index, or policy failure.
    pub async fn dispatch_discover(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let parsed: BrokerDiscoverArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let brokers_static = !session.brokered_static_tools.is_empty();
        // Generated reads are entity capabilities plus any root without an
        // entity. Without brokered static tools the search covers only
        // those; with them, an unfiltered search covers both families.
        let generated = |entry: &AiCapabilityIndexEntry| {
            matches!(
                entry.kind,
                AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery
            )
        };
        let admit: Box<dyn Fn(&AiCapabilityIndexEntry) -> bool + Send + Sync> = match parsed.kind {
            Some(AiCapabilityKind::GeneratedQuery) => Box::new(generated),
            Some(AiCapabilityKind::GeneratedEntity) => {
                Box::new(|entry: &AiCapabilityIndexEntry| {
                    entry.kind == AiCapabilityKind::GeneratedEntity
                })
            }
            Some(AiCapabilityKind::ReviewedStatic) if brokers_static => {
                let session = session.clone();
                Box::new(move |entry: &AiCapabilityIndexEntry| session.brokers_static_entry(entry))
            }
            Some(_) => return Err(malformed_broker_arguments()),
            None => {
                let session = session.clone();
                Box::new(move |entry: &AiCapabilityIndexEntry| {
                    generated(entry) || session.brokers_static_entry(entry)
                })
            }
        };
        let query = AiCapabilitySearchQuery {
            text: parsed.text,
            namespace: parsed.namespace,
            kind: None,
            entity_or_operation: parsed.entity_or_class,
            maximum_results: parsed.maximum_results,
        };
        let result = self
            .search_admitted(principal_reference, run, &query, false, admit)
            .await?;
        let value = json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "indexFingerprint": result.index_set_fingerprint,
            "candidates": result
                .candidates
                .iter()
                .map(candidate_value)
                .collect::<Vec<_>>(),
        });
        self.cache_discovery(principal_reference, run, &result);
        session.record_search(result);
        Ok(value)
    }

    /// Dispatches client-deferred discovery and atomically loads exactly the
    /// generated-query candidates returned for the next continuation.
    ///
    /// Unlike the fixed broker, client-deferred delivery does not expose a
    /// separate describe operation. The returned candidate set is therefore
    /// constrained to generated reads, capped by the deferred-definition
    /// limit, freshly loaded under current authority, and installed verbatim
    /// by the coordinator after the durable discovery outcome commits.
    pub(crate) async fn dispatch_client_deferred_discover(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let parsed: BrokerDiscoverArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if parsed
            .kind
            .is_some_and(|kind| kind != AiCapabilityKind::GeneratedQuery)
            || parsed.maximum_results > session.limits().maximum_deferred_definitions
        {
            return Err(malformed_broker_arguments());
        }
        let query = AiCapabilitySearchQuery {
            text: parsed.text,
            namespace: parsed.namespace,
            kind: Some(AiCapabilityKind::GeneratedQuery),
            entity_or_operation: parsed.entity_or_class,
            maximum_results: parsed.maximum_results,
        };
        // Client-deferred delivery installs one exact definition per root,
        // so it ranks roots: an entity's roots stand in for the entity.
        let result = self
            .search_admitted(principal_reference, run, &query, true, |_| true)
            .await?;
        if result.candidates.len() > usize::from(session.limits().maximum_deferred_definitions) {
            return Err(AiError::InvalidConfiguration(
                "deferred discovery exceeded its exact definition bound".to_owned(),
            ));
        }
        let mut loaded = Vec::with_capacity(result.candidates.len());
        for candidate in &result.candidates {
            let binding = self
                .load(principal_reference, run, &result, &candidate.id)
                .await?;
            loaded.push((binding.audit_reference(), binding));
        }
        let value = json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "indexFingerprint": result.index_set_fingerprint,
            "candidates": result
                .candidates
                .iter()
                .map(candidate_value)
                .collect::<Vec<_>>(),
        });
        session.record_deferred_search(result, loaded);
        Ok(value)
    }
}
