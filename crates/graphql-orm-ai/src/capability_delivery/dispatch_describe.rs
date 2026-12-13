//! Describe and describe-type dispatch.

use agql_auth::PrincipalReference;

use super::arguments::{BrokerDescribeArguments, BrokerDescribeTypeArguments, valid_graphql_name};
use super::broker::AiCapabilityDiscoveryBroker;
use super::candidates::candidate_reference_fence;
use super::description::{
    AiCapabilityDescribedOperation, AiCapabilityDescription, planning_contract,
};
use super::loaded_binding::AiLoadedCapabilityBinding;
use super::refusals::{malformed_broker_arguments, stale_capability, stale_selection};
use super::response_bounds::{DESCRIBE_BYTES_EXCEEDED, bound_metadata};
use super::session::AiCapabilityBrokerSession;
use super::session_binding::AiCapabilityRunBinding;
use super::type_request::AiCapabilityTypeRequest;
use crate::{AiCapabilityKind, AiError, AiToolId};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.describe` call.
    ///
    /// The model names the candidate by the opaque `candidateReference` a
    /// discover or browse call of this run returned. The reference resolves
    /// only for the principal reference, AI session, run, attempt and
    /// provider session it was issued to, from this session or, when enabled,
    /// the unexpired discovery cache, and only against the exact search
    /// snapshot it was issued with, while that search is retained. An unknown
    /// identifier, an unknown or evicted reference, one issued to another run
    /// and an earlier contract's `candidateFingerprint` are all reported as
    /// one bounded retryable [`AI_CAPABILITY_SELECTION_STALE`](super::AI_CAPABILITY_SELECTION_STALE), so describe
    /// cannot be used to probe for capabilities the current principal cannot
    /// see.
    ///
    /// A held candidate whose server-side fingerprints have moved is loaded
    /// from the current index under current policy. When what this principal
    /// is shown of it is unchanged, the change lies only in state it cannot
    /// see and the description is returned; otherwise the call is the
    /// distinct retryable [`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE), telling the model to
    /// discover and describe again.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments, an unheld
    /// selection ([`AI_CAPABILITY_SELECTION_STALE`](super::AI_CAPABILITY_SELECTION_STALE)) or a drifted one
    /// ([`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE)), and [`AiError::Forbidden`] when current host
    /// policy no longer permits the exact candidate.
    pub async fn dispatch_describe(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityDescription, AiError> {
        self.dispatch_rendered_describe(principal_reference, run, session, arguments, Ok)
            .await
    }

    pub(crate) async fn dispatch_rendered_describe<T>(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        render: impl FnOnce(AiCapabilityDescription) -> Result<T, AiError>,
    ) -> Result<T, AiError> {
        // Earlier broker contracts named a discover candidate by its entry
        // fingerprint. A replayed call holds no selection, whatever the value
        // of that member or any other: it is answered before the arguments
        // are parsed, and the model discovers again.
        if arguments
            .as_object()
            .is_some_and(|object| object.contains_key("candidateFingerprint"))
        {
            return Err(stale_selection());
        }
        let parsed: BrokerDescribeArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let (description, loaded) = self
            .prepare_description(principal_reference, run, session, parsed)
            .await?;
        let output = render(description)?;
        session.record_loaded(loaded, true);
        Ok(output)
    }

    async fn prepare_description(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        parsed: BrokerDescribeArguments,
    ) -> Result<(AiCapabilityDescription, AiLoadedCapabilityBinding), AiError> {
        let reference = parsed
            .candidate_reference
            .filter(|reference| crate::valid_sha256(reference))
            .ok_or_else(malformed_broker_arguments)?;
        let capability_id = AiToolId::parse(parsed.capability_id).map_err(|_| stale_selection())?;
        // A discovered or browsed candidate names an opaque reference that
        // only the run it was issued to resolves, from its own session or
        // the discovery cache, to the exact snapshot it was issued with.
        let fence = candidate_reference_fence(principal_reference, run);
        let (search, shown) = session
            .issued_reference(&capability_id, &reference, &fence)
            .or_else(|| self.cached_discovery(&fence, &capability_id, &reference))
            .ok_or_else(stale_selection)?;
        let candidate = search
            .candidates
            .iter()
            .find(|candidate| candidate.id == capability_id)
            .ok_or_else(stale_selection)?;
        self.describe_candidate(principal_reference, run, session, candidate, &shown)
            .await
    }

    pub(super) async fn describe_candidate(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        candidate: &crate::AiCapabilitySearchCandidate,
        shown: &str,
    ) -> Result<(AiCapabilityDescription, AiLoadedCapabilityBinding), AiError> {
        let capability_id = &candidate.id;
        // Admission is decided from the held candidate first: a candidate
        // this run's rules or brokered tools do not reach is a stale
        // selection, never a distinguishable catalogue-drift outcome.
        if !session.brokers_candidate(candidate) {
            return Err(stale_selection());
        }
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        // The run holds this exact candidate, so reporting catalogue drift
        // discloses nothing the principal was not already shown.
        let (index, entry) = indexes.entry(capability_id).ok_or_else(stale_capability)?;
        // A static tool is loadable only while this run brokers its exact
        // fingerprint. A cached discovery from a run that did, or any other
        // capability family, is the same stale selection as an unknown ID.
        if !session.brokers_entry(index, entry) {
            return Err(stale_selection());
        }
        if candidate.kind != entry.kind {
            return Err(AiError::Forbidden);
        }
        let loaded = self
            .load_entry(&principal, run, &indexes, index, entry)
            .await?;
        // What this principal is shown now, including every admitted
        // sibling root, must be what discovery showed it, whether or not
        // state hidden from it has drifted since: the candidate is loaded
        // from the current index, and any change it can see is stale.
        if loaded.visible_fingerprint != shown {
            return Err(stale_capability());
        }
        let loaded_reference = loaded.audit_reference();
        let expires_in_seconds = (loaded.expires_at - self.clock.now())
            .whole_seconds()
            .max(0);
        let contract = planning_contract(entry, &loaded, &loaded_reference, expires_in_seconds);
        bound_metadata(
            &contract,
            session.limits().maximum_describe_bytes as usize,
            DESCRIBE_BYTES_EXCEEDED,
        )?;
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
            loaded_reference,
            capability_id: loaded.capability_id.clone(),
            capability_kind: loaded.capability_kind,
            capability_fingerprint: loaded.capability_fingerprint.clone(),
            operations,
            contract,
        };
        Ok((description, loaded))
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
    /// or expired reference ([`AI_CAPABILITY_SELECTION_STALE`](super::AI_CAPABILITY_SELECTION_STALE)), drift
    /// ([`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE)) or an operation the description did not
    /// return ([`AI_CAPABILITY_OPERATION_INVALID`](super::AI_CAPABILITY_OPERATION_INVALID)), and
    /// [`AiError::Forbidden`] for revocation or substitution.
    pub async fn dispatch_describe_type(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<AiCapabilityTypeRequest, AiError> {
        self.dispatch_rendered_describe_type(
            principal_reference,
            run,
            session,
            arguments,
            session.limits().maximum_describe_bytes,
            Ok,
        )
        .await
    }

    pub(crate) async fn dispatch_rendered_describe_type<T>(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: u32,
        render: impl FnOnce(AiCapabilityTypeRequest) -> Result<T, AiError>,
    ) -> Result<T, AiError> {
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
        let snapshot = self.loaded_operation_snapshot(run, session, &parsed.loaded_reference)?;
        let loaded = &snapshot.loaded;
        let (target, current) = self
            .prepare_loaded_operation(
                principal_reference,
                run,
                session,
                &snapshot,
                parsed.operation.as_deref(),
            )
            .await?;
        let indexes = &snapshot.indexes;
        let field_descriptions = indexes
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
        let output = render(AiCapabilityTypeRequest {
            field_descriptions,
            maximum_bytes,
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
        })?;
        session.replace_loaded(current);
        session.record_describe_type();
        Ok(output)
    }
}
