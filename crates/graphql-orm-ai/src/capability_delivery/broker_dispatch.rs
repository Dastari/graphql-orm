//! Frozen broker operation dispatch for discover, describe, describe-type, and execute.

use std::collections::BTreeSet;

use agql_auth::PrincipalReference;
use serde_json::json;

use crate::{AiCapabilityIndexEntry, AiCapabilityKind, AiCapabilitySearchQuery, AiError, AiToolId};

use super::arguments::{
    BrokerDescribeArguments, BrokerDescribeTypeArguments, BrokerDiscoverArguments,
    BrokerExecuteArguments, insert_broker_argument, malformed_broker_arguments, stale_capability,
    stale_selection, valid_broker_selection_path, valid_graphql_name,
};
use super::binding::{AiCapabilityRunBinding, verify_search_binding};
use super::broker::AiCapabilityDiscoveryBroker;
use super::contracts::{
    AiCapabilityDescribedOperation, AiCapabilityDescription, AiCapabilityExecution,
    AiCapabilityTypeRequest, candidate_value, planning_contract,
};
use super::limits::AI_CAPABILITY_BROKER_VERSION;
use super::session::AiCapabilityBrokerSession;
#[cfg(doc)]
use super::{AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE};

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

    /// Dispatches one frozen `graphql.capabilities.describe_type` call up to
    /// the rendering of the page.
    ///
    /// The loaded reference must be one this run holds and has not expired;
    /// the capability and the chosen operation are then checked against the
    /// current index and host policy exactly as at execute. The returned
    /// request names the exact root whose signature the host renders.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, an unheld
    /// or expired reference ([`AI_CAPABILITY_SELECTION_STALE`]), drift
    /// ([`AI_CAPABILITY_STALE`]) or an operation the description did not
    /// return ([`AI_CAPABILITY_OPERATION_INVALID`]), and
    /// [`AiError::Forbidden`] for revocation or substitution.
    pub async fn dispatch_describe_type(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityTypeRequest, AiError> {
        let parsed: BrokerDescribeTypeArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.loaded_reference)
            || parsed.type_name.is_empty()
            || parsed.type_name.len() > 512
            || parsed.type_name.chars().any(char::is_control)
            || parsed
                .operation
                .as_ref()
                .is_some_and(|operation| !valid_graphql_name(operation))
            || parsed.offset.is_some_and(|offset| offset > 1_000_000)
            || parsed
                .limit
                .is_some_and(|limit| !(1..=crate::AI_CAPABILITY_TYPE_PAGE_MAXIMUM).contains(&limit))
        {
            return Err(malformed_broker_arguments());
        }
        let loaded = session
            .loaded(&parsed.loaded_reference)
            .ok_or_else(stale_selection)?;
        if self.clock.now() > loaded.expires_at {
            return Err(stale_selection());
        }
        if loaded.capability_kind == AiCapabilityKind::ReviewedStatic
            && !session
                .brokered_static_tools
                .contains(&loaded.capability_fingerprint)
        {
            return Err(AiError::Forbidden);
        }
        let target = self
            .authorize_loaded_operation(
                principal_reference,
                run,
                &loaded,
                parsed.operation.as_deref(),
            )
            .await?;
        let field_descriptions = self
            .current_indexes
            .current_index_set(run)?
            .entry(&loaded.capability_id)
            .map(|(_, entry)| {
                entry
                    .scalar_fields
                    .iter()
                    .map(|field| (field.name.clone(), field.description.clone()))
                    .chain(entry.relationships.iter().map(|relationship| {
                        (relationship.name.clone(), relationship.description.clone())
                    }))
                    .collect()
            })
            .unwrap_or_default();
        session.record_describe_type();
        Ok(AiCapabilityTypeRequest {
            field_descriptions,
            operation: AiCapabilityDescribedOperation {
                operation_name: target.operation_name,
                capability_id: target.capability_id,
                capability_kind: target.capability_kind,
                capability_fingerprint: target.capability_fingerprint,
            },
            type_name: parsed.type_name,
            offset: parsed.offset.unwrap_or(0),
            limit: parsed
                .limit
                .unwrap_or(crate::AI_CAPABILITY_TYPE_PAGE_DEFAULT),
        })
    }

    /// Dispatches one frozen `graphql.capabilities.execute` call up to, but
    /// not including, the resolver.
    ///
    /// Only a generated read capability is executable through the frozen
    /// broker; reviewed static tools, mutations, and subscriptions retain
    /// their own exact delivery and approval contracts and fail closed here.
    /// The returned closed plan contains public names and finite typed values
    /// only and is compiled by the authoritative schema-derived compiler.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, for an
    /// unknown loaded reference or an expired binding
    /// ([`AI_CAPABILITY_SELECTION_STALE`]), and for a loaded capability whose
    /// index, schema, catalogue, entry or policy fingerprint has drifted
    /// ([`AI_CAPABILITY_STALE`]). Returns [`AiError::Forbidden`] for a non-read
    /// capability or any revocation or substitution.
    pub async fn authorize_broker_execution(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityExecution, AiError> {
        let parsed: BrokerExecuteArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        if !crate::valid_sha256(&parsed.loaded_reference) {
            return Err(malformed_broker_arguments());
        }
        let loaded = session
            .loaded(&parsed.loaded_reference)
            .ok_or_else(stale_selection)?;
        if self.clock.now() > loaded.expires_at {
            return Err(stale_selection());
        }
        let static_tool = match loaded.capability_kind {
            AiCapabilityKind::GeneratedQuery | AiCapabilityKind::GeneratedEntity => false,
            AiCapabilityKind::ReviewedStatic
                if session
                    .brokered_static_tools
                    .contains(&loaded.capability_fingerprint) =>
            {
                true
            }
            _ => return Err(AiError::Forbidden),
        };
        if parsed
            .operation
            .as_ref()
            .is_some_and(|operation| !valid_graphql_name(operation))
        {
            return Err(malformed_broker_arguments());
        }
        let target = self
            .authorize_loaded_operation(
                principal_reference,
                run,
                &loaded,
                parsed.operation.as_deref(),
            )
            .await?;
        if static_tool {
            let indexes = self.current_indexes.current_index_set(run)?;
            if !indexes
                .entry(&loaded.capability_id)
                .is_some_and(|(_, entry)| session.brokers_static_entry(entry))
            {
                return Err(AiError::Forbidden);
            }
        }
        if parsed.arguments.len() > 64
            || parsed.selections.len() > 256
            || parsed
                .selections
                .iter()
                .any(|selection| !valid_broker_selection_path(selection))
            || parsed.relationship_arguments.len() > 64
            || parsed.relationship_maximum_items.len() > 64
            || parsed
                .maximum_items
                .is_some_and(|maximum| !(1..=10_000).contains(&maximum))
        {
            return Err(malformed_broker_arguments());
        }
        let mut plan_arguments = serde_json::Value::Object(serde_json::Map::new());
        let mut seen_arguments = BTreeSet::new();
        for argument in parsed.arguments {
            insert_broker_argument(
                &mut plan_arguments,
                &argument.name,
                argument.value,
                &mut seen_arguments,
            )?;
        }
        let mut selections = parsed.selections;
        selections.sort_unstable();
        if selections.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(malformed_broker_arguments());
        }
        let mut relationship_arguments = serde_json::Map::new();
        for relationship in parsed.relationship_arguments {
            if !valid_broker_selection_path(&relationship.path)
                || relationship.arguments.len() > 64
                || relationship_arguments.contains_key(&relationship.path)
            {
                return Err(malformed_broker_arguments());
            }
            let mut arguments = serde_json::Value::Object(serde_json::Map::new());
            let mut seen = BTreeSet::new();
            for argument in relationship.arguments {
                insert_broker_argument(&mut arguments, &argument.name, argument.value, &mut seen)?;
            }
            relationship_arguments.insert(relationship.path, arguments);
        }
        let mut relationship_maximum_items = serde_json::Map::new();
        for relationship in parsed.relationship_maximum_items {
            if !valid_broker_selection_path(&relationship.path)
                || !(1..=10_000).contains(&relationship.maximum_items)
                || relationship_maximum_items
                    .insert(relationship.path, json!(relationship.maximum_items))
                    .is_some()
            {
                return Err(malformed_broker_arguments());
            }
        }
        if static_tool {
            // A static tool has a fixed server-authored document: it takes
            // arguments only.
            if !selections.is_empty()
                || !relationship_arguments.is_empty()
                || !relationship_maximum_items.is_empty()
                || parsed.maximum_items.is_some()
            {
                return Err(malformed_broker_arguments());
            }
            session.record_execute();
            return Ok(AiCapabilityExecution {
                capability_id: target.capability_id,
                capability_kind: target.capability_kind,
                capability_fingerprint: target.capability_fingerprint,
                audit_reference: loaded.audit_reference(),
                plan: plan_arguments,
            });
        }
        let mut plan = serde_json::Map::from_iter([
            ("arguments".to_owned(), plan_arguments),
            ("selections".to_owned(), json!(selections)),
            (
                "relationshipArguments".to_owned(),
                serde_json::Value::Object(relationship_arguments),
            ),
            (
                "relationshipMaximumItems".to_owned(),
                serde_json::Value::Object(relationship_maximum_items),
            ),
        ]);
        if let Some(maximum_items) = parsed.maximum_items {
            plan.insert("maximumItems".to_owned(), json!(maximum_items));
        }
        session.record_execute();
        Ok(AiCapabilityExecution {
            capability_id: target.capability_id,
            capability_kind: target.capability_kind,
            capability_fingerprint: target.capability_fingerprint,
            audit_reference: loaded.audit_reference(),
            plan: serde_json::Value::Object(plan),
        })
    }
}
