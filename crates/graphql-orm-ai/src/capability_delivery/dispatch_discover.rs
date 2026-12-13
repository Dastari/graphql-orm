//! Fixed-broker and client-deferred discovery dispatch.

use std::sync::Arc;

use agql_auth::PrincipalReference;
use serde_json::json;

use super::arguments::BrokerDiscoverArguments;
use super::broker::AiCapabilityDiscoveryBroker;
use super::candidates::{
    CandidateReference, IssuedSearch, candidate_reference_fence, candidate_value,
    fixed_candidate_value,
};
use super::constants::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION,
};
use super::refusals::malformed_broker_arguments;
use super::response_bounds::{DISCOVERY_BYTES_EXCEEDED, bound_metadata};
use super::session::AiCapabilityBrokerSession;
use super::session_binding::AiCapabilityRunBinding;
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityKind, AiCapabilitySearchQuery, AiError,
    AiToolCatalog,
};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.discover` call.
    ///
    /// The result is bounded authority-neutral generated-query metadata: it contains no
    /// argument schema, GraphQL document, target, resolver, or credential, and
    /// it grants no load or execution authority. It covers generated reads,
    /// the reviewed static tools this run brokers and, only when the session
    /// brokers mutations and the classified coordinator's bound rules admit
    /// them ([`AiCapabilityBrokerSession::with_brokered_mutations`]),
    /// generated mutations, and, only when the session brokers subscriptions
    /// ([`AiCapabilityBrokerSession::with_brokered_subscriptions`]),
    /// generated subscriptions of an index compiled in process. Every
    /// returned candidate has already passed current host policy for the
    /// current principal.
    ///
    /// The result carries no index or entry fingerprint: those hash entries
    /// host policy may hide from this principal. Each candidate instead has a
    /// fresh opaque `candidateReference` that describe accepts only from the
    /// run it was issued to.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed broker arguments or a response
    /// above the session byte cap, and
    /// fails closed on rehydration, index, or policy failure.
    pub async fn dispatch_discover(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let (value, issued) = self
            .prepare_discovery(
                principal_reference,
                run,
                session,
                arguments,
                session.limits().maximum_describe_bytes as usize,
            )
            .await?;
        self.publish_discovery(session, issued);
        Ok(value)
    }

    async fn prepare_discovery(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: usize,
    ) -> Result<(serde_json::Value, IssuedSearch), AiError> {
        let parsed: BrokerDiscoverArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let brokers_static = !session.brokered_static_tools.is_empty();
        // Generated reads are entity capabilities plus any root without an
        // entity. Without brokered static tools the search covers only
        // those; with them, an unfiltered search covers both families.
        let admit: fn(
            &AiCapabilityBrokerSession,
            &AiCapabilityIndex,
            &AiCapabilityIndexEntry,
        ) -> bool = match parsed.kind {
            Some(AiCapabilityKind::GeneratedQuery) => |_, _, entry| {
                matches!(
                    entry.kind,
                    AiCapabilityKind::GeneratedEntity | AiCapabilityKind::GeneratedQuery
                )
            },
            Some(AiCapabilityKind::GeneratedEntity) => {
                |_, _, entry| entry.kind == AiCapabilityKind::GeneratedEntity
            }
            Some(AiCapabilityKind::ReviewedStatic) if brokers_static => {
                |session, _, entry| session.brokers_static_entry(entry)
            }
            Some(AiCapabilityKind::GeneratedMutation) if session.brokers_mutations() => {
                AiCapabilityBrokerSession::brokers_mutation_entry
            }
            Some(AiCapabilityKind::GeneratedSubscription) if session.brokers_subscriptions() => {
                AiCapabilityBrokerSession::brokers_subscription_entry
            }
            Some(_) => return Err(malformed_broker_arguments()),
            None => AiCapabilityBrokerSession::brokers_entry,
        };
        let query = AiCapabilitySearchQuery {
            text: parsed.text,
            namespace: parsed.namespace,
            kind: None,
            entity_or_operation: parsed.entity_or_class,
            maximum_results: parsed.maximum_results,
        };
        let (result, visible) = self
            .search_admitted(principal_reference, run, &query, false, |index, entry| {
                admit(session, index, entry)
            })
            .await?;
        // Each candidate carries a fresh opaque reference bound to this
        // principal and run, and to this exact snapshot. The index-set and
        // entry fingerprints hash entries host policy hides from this
        // principal, so they stay server-side.
        let fence = candidate_reference_fence(principal_reference, run);
        let references = result
            .candidates
            .iter()
            .zip(visible)
            .map(|(candidate, visible)| CandidateReference::issue(candidate, visible))
            .collect::<Vec<_>>();
        let value = json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "candidates": result
                .candidates
                .iter()
                .zip(&references)
                .map(|(candidate, reference)| fixed_candidate_value(candidate, reference, true))
                .collect::<Vec<_>>(),
        });
        bound_metadata(&value, maximum_bytes, DISCOVERY_BYTES_EXCEEDED)?;
        Ok((
            value,
            IssuedSearch {
                fence,
                search: Arc::new(result),
                references,
            },
        ))
    }

    fn publish_discovery(&self, session: &AiCapabilityBrokerSession, issued: IssuedSearch) {
        self.cache_discovery(&issued);
        session.record_search(issued);
    }

    /// Dispatches fixed-broker discovery with the registered query catalog.
    ///
    /// If the session opts in with
    /// [`AiCapabilityBrokerSession::with_scoped_discovery_descriptions`],
    /// discovery can attach an `inlineDescription` to one explicitly scoped
    /// entity candidate. It describes unambiguous list and continuable
    /// keyset ID reads. The complete response must fit both 8 KiB and
    /// `maximum_output_bytes`; the description also fits the session's
    /// describe bound. Otherwise callers can use ordinary describe.
    ///
    /// An attached `loadedReference` is a genuine run-bound describe
    /// reference. Execution still checks the current principal, current
    /// capability and host policy, and ordinary resolver authorization.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::dispatch_discover`].
    pub async fn dispatch_discover_with_catalog(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        catalog: &AiToolCatalog,
        maximum_output_bytes: usize,
    ) -> Result<serde_json::Value, AiError> {
        const MAXIMUM_INLINE_DISCOVERY_BYTES: usize = 8 * 1024;
        let bound;
        let broker = if self.active_targets.is_some() && self.active_capability_targets.is_none() {
            bound = self.clone().with_active_tool_catalog(catalog);
            &bound
        } else {
            self
        };
        let maximum_bytes =
            maximum_output_bytes.min(session.limits().maximum_describe_bytes as usize);
        let (mut result, issued) = broker
            .prepare_discovery(principal_reference, run, session, arguments, maximum_bytes)
            .await?;
        let mut inline_loaded = None;
        if session.scoped_discovery_descriptions
            && !session.uses_inline_describe_schema()
            && arguments["kind"] == "generated_entity"
            && arguments["maximumResults"]
                .as_u64()
                .is_some_and(|limit| limit >= 2)
            && let (Some(namespace), Some(entity)) = (
                arguments["namespace"].as_str(),
                arguments["entityOrClass"].as_str(),
            )
            && let ([candidate], [reference]) = (
                issued.search.candidates.as_slice(),
                issued.references.as_slice(),
            )
            && candidate.namespace == namespace
            && candidate.entity_name.as_deref() == Some(entity)
            && let Ok((description, mut loaded)) = broker
                .describe_candidate(
                    principal_reference,
                    run,
                    session,
                    candidate,
                    &reference.visible_fingerprint,
                )
                .await
            && let Some(description) =
                description.for_inline_id_reads(catalog, maximum_bytes as u32)
        {
            loaded.operations.retain(|operation| {
                description
                    .operations()
                    .iter()
                    .any(|described| described.capability_id() == &operation.capability_id)
            });
            loaded.described_roots_only = true;
            let candidate = result["candidates"][0]
                .as_object_mut()
                .expect("candidate is an object");
            candidate.insert(
                "inlineDescription".to_owned(),
                description.into_model_result(),
            );
            let limit = maximum_bytes.min(MAXIMUM_INLINE_DISCOVERY_BYTES);
            if serde_json::to_vec(&result).is_ok_and(|bytes| bytes.len() <= limit) {
                inline_loaded = Some(loaded);
            } else {
                result["candidates"][0]
                    .as_object_mut()
                    .expect("candidate is an object")
                    .remove("inlineDescription");
            }
        }
        self.publish_discovery(session, issued);
        if let Some(loaded) = inline_loaded {
            session.record_loaded(loaded, false);
        }
        Ok(result)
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
        maximum_bytes: usize,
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
        let (result, _) = self
            .search_admitted(principal_reference, run, &query, true, |_, _| true)
            .await?;
        if result.candidates.len() > usize::from(session.limits().maximum_deferred_definitions) {
            return Err(AiError::InvalidConfiguration(
                "deferred discovery exceeded its exact definition bound".to_owned(),
            ));
        }
        // Client-deferred delivery keeps its version 2 response: its
        // definition, session binding and disclosure contract are unchanged
        // by broker version 3.
        let value = json!({
            "version": AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION,
            "indexFingerprint": result.index_set_fingerprint,
            "candidates": result
                .candidates
                .iter()
                .map(|candidate| {
                    let mut value = candidate_value(candidate);
                    if let Some(object) = value.as_object_mut() {
                        object.insert(
                            "candidateFingerprint".to_owned(),
                            json!(candidate.entry_fingerprint),
                        );
                    }
                    value
                })
                .collect::<Vec<_>>(),
        });
        bound_metadata(&value, maximum_bytes, DISCOVERY_BYTES_EXCEEDED)?;
        let mut loaded = Vec::with_capacity(result.candidates.len());
        for candidate in &result.candidates {
            let binding = self
                .load(principal_reference, run, &result, &candidate.id)
                .await?;
            loaded.push((binding.audit_reference(), binding));
        }
        session.record_deferred_search(result, loaded);
        Ok(value)
    }
}
