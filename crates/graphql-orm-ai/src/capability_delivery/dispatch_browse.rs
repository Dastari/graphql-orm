//! Hierarchical browse dispatch.

use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::PrincipalReference;
use serde_json::json;

use super::arguments::{BrokerBrowseArguments, BrowseLevel, valid_browse_name};
use super::broker::AiCapabilityDiscoveryBroker;
use super::candidates::{
    CandidateReference, IssuedSearch, candidate_reference_fence, empty_browse_page,
    fixed_candidate_value,
};
use super::constants::{AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET, AI_CAPABILITY_BROWSE_PAGE_MAXIMUM};
use super::fingerprints::visible_fingerprint;
use super::refusals::malformed_broker_arguments;
use super::response_bounds::{BROWSE_BYTES_EXCEEDED, bound_metadata};
use super::session::AiCapabilityBrokerSession;
use super::session_binding::AiCapabilityRunBinding;
use crate::{
    AiCapabilityIndexEntry, AiCapabilityIndexSetSearchResult, AiCapabilityKind, AiError, AiToolId,
};

impl AiCapabilityDiscoveryBroker {
    /// Dispatches one frozen `graphql.capabilities.browse` call.
    ///
    /// Browsing lists the current top-level capabilities by hierarchy:
    /// `namespaces` lists the logical namespaces, `capabilities` the
    /// capabilities of one namespace (optionally of one entity), and
    /// `operations` the operations of one entity capability. It covers the
    /// capabilities discovery covers: generated reads and the reviewed static
    /// tools this run brokers.
    ///
    /// Host policy decides every listed entry, with each entity's grouped
    /// roots, in one batch before anything is counted or paged, exactly as
    /// for discovery: a namespace, capability or operation appears only when
    /// current policy admits it, and an entity only with its admitted roots.
    /// Policy is decided in batches bounded by
    /// [`Self::with_maximum_discovery_authorizations`], and browsing stops
    /// once the requested page is decided, so hidden entries change how much
    /// policy work is done, never the response. Listed capabilities are
    /// retained, with their references, like discovery candidates. Each
    /// operation also has its own capability ID and reference for a
    /// single-operation description. Describe reapplies current policy.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for malformed arguments or
    /// [`AI_CAPABILITY_DISCOVERY_TOO_BROAD`](super::AI_CAPABILITY_DISCOVERY_TOO_BROAD), and fails closed on
    /// rehydration, index, or policy failure.
    pub async fn dispatch_browse(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        self.dispatch_bounded_browse(
            principal_reference,
            run,
            session,
            arguments,
            session.limits().maximum_describe_bytes as usize,
        )
        .await
    }

    pub(crate) async fn dispatch_bounded_browse(
        &self,
        principal_reference: &PrincipalReference,
        run: &AiCapabilityRunBinding,
        session: &AiCapabilityBrokerSession,
        arguments: &serde_json::Value,
        maximum_bytes: usize,
    ) -> Result<serde_json::Value, AiError> {
        let parsed: BrokerBrowseArguments =
            serde_json::from_value(arguments.clone()).map_err(|_| malformed_broker_arguments())?;
        let (namespace, entity) = match parsed.level {
            BrowseLevel::Namespaces if parsed.namespace.is_none() && parsed.entity.is_none() => {
                (None, None)
            }
            BrowseLevel::Capabilities if parsed.namespace.is_some() => {
                (parsed.namespace.as_deref(), parsed.entity.as_deref())
            }
            BrowseLevel::Operations if parsed.namespace.is_some() && parsed.entity.is_some() => {
                (parsed.namespace.as_deref(), parsed.entity.as_deref())
            }
            _ => return Err(malformed_broker_arguments()),
        };
        let offset = parsed.offset.unwrap_or(0);
        let limit = parsed.limit.unwrap_or(AI_CAPABILITY_BROWSE_PAGE_MAXIMUM);
        if [namespace, entity]
            .into_iter()
            .flatten()
            .any(|name| !valid_browse_name(name))
            || offset > AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET
            || !(1..=AI_CAPABILITY_BROWSE_PAGE_MAXIMUM).contains(&limit)
        {
            return Err(malformed_broker_arguments());
        }
        let principal = self.rehydrate(principal_reference).await?;
        let indexes = self.current_index_set(run)?;
        let mut listed = indexes.browse_matches(namespace, entity)?;
        listed.retain(|candidate| {
            let entry = candidate.entry();
            match parsed.level {
                // Operations belong to an entity capability alone.
                BrowseLevel::Operations => entry.kind == AiCapabilityKind::GeneratedEntity,
                _ => session.brokers_entry(candidate.index(), entry),
            }
        });
        // Policy decides the listed entries in order, in batches of at most
        // `batch_size` decisions, and stops once the requested page is
        // decided: the first `offset + limit + 1` admitted results. What is
        // returned is therefore exactly the admitted prefix, whatever hidden
        // entries the listing holds. Hidden entries change only how much
        // policy work is done, never the response.
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let wanted = start.saturating_add(usize::from(limit)).saturating_add(1);
        let batch_size = self.policy_batch_size();
        let mut kept = Vec::new();
        let mut found_namespaces = BTreeSet::<&str>::new();
        let mut position = 0;
        loop {
            let decided = match parsed.level {
                BrowseLevel::Namespaces => found_namespaces.len() >= wanted,
                BrowseLevel::Capabilities => kept.len() >= wanted,
                // Two admitted entities of one name are ambiguous.
                BrowseLevel::Operations => kept.len() >= 2,
            };
            if decided || position >= listed.len() {
                break;
            }
            let mut chunk = Vec::new();
            let mut decisions = 0_usize;
            while let Some(candidate) = listed.get(position) {
                // A namespace already listed needs no further decisions.
                if parsed.level == BrowseLevel::Namespaces
                    && found_namespaces.contains(candidate.entry().namespace.as_str())
                {
                    position += 1;
                    continue;
                }
                let size = 1 + candidate.entry().operations.len();
                if !chunk.is_empty() && decisions + size > batch_size {
                    break;
                }
                chunk.push(*candidate);
                decisions += size;
                position += 1;
            }
            if chunk.is_empty() {
                break;
            }
            for admitted in
                Box::pin(self.admit_matches(&principal, run, &chunk, false, decisions)).await?
            {
                if parsed.level == BrowseLevel::Namespaces {
                    found_namespaces.insert(admitted.0.entry().namespace.as_str());
                }
                kept.push(admitted);
            }
        }
        let page = |total: usize| {
            let end = start.saturating_add(usize::from(limit)).min(total);
            let next = (end < total).then_some(end);
            (start.min(total)..end, next)
        };
        let mut value = empty_browse_page(parsed.level);
        let object = value
            .as_object_mut()
            .ok_or_else(|| AiError::InvalidConfiguration("browse result is invalid".to_owned()))?;
        // Listed capabilities carry an opaque per-run reference in place of
        // their entry fingerprint; describe resolves it server-side, only
        // for the same principal and run.
        let fence = candidate_reference_fence(principal_reference, run);
        let mut references = Vec::new();
        let mut reference_for = |candidate: &crate::AiCapabilitySearchCandidate,
                                 entry: &AiCapabilityIndexEntry,
                                 admitted: &BTreeSet<AiToolId>| {
            let reference =
                CandidateReference::issue(candidate, visible_fingerprint(entry, admitted));
            references.push(reference.clone());
            reference
        };
        let mut retained = Vec::new();
        match parsed.level {
            BrowseLevel::Namespaces => {
                // Listed in namespace order: each namespace with at least one
                // admitted capability, without a count, which would need
                // every entry decided.
                let namespaces = found_namespaces.into_iter().collect::<Vec<_>>();
                let (range, next) = page(namespaces.len());
                object.insert("nextOffset".to_owned(), json!(next));
                object.insert(
                    "namespaces".to_owned(),
                    namespaces[range]
                        .iter()
                        .map(|namespace| json!({"namespace": namespace}))
                        .collect(),
                );
            }
            BrowseLevel::Capabilities => {
                let (range, next) = page(kept.len());
                let mut items = Vec::new();
                for (candidate, admitted) in &kept[range] {
                    let summary = candidate.admitted_candidate(admitted);
                    items.push(fixed_candidate_value(
                        &summary,
                        &reference_for(&summary, candidate.entry(), admitted),
                        true,
                    ));
                    retained.push(summary);
                }
                object.insert("nextOffset".to_owned(), json!(next));
                object.insert("capabilities".to_owned(), items.into());
            }
            BrowseLevel::Operations => {
                let (candidate, admitted) = match kept.as_slice() {
                    // An unknown entity and one policy denies look the same.
                    [] => {
                        bound_metadata(&value, maximum_bytes, BROWSE_BYTES_EXCEEDED)?;
                        session.record_browse(None);
                        return Ok(value);
                    }
                    [only] => only,
                    _ => return Err(malformed_broker_arguments()),
                };
                let operations = candidate
                    .iter_grouped_roots()
                    .filter(|root| admitted.contains(&root.entry().id))
                    .collect::<Vec<_>>();
                let (range, next) = page(operations.len());
                let summary = candidate.admitted_candidate(admitted);
                // The header carries no operation list: the page below is
                // the only one, and it honours the requested limit.
                object.insert(
                    "capability".to_owned(),
                    fixed_candidate_value(
                        &summary,
                        &reference_for(&summary, candidate.entry(), admitted),
                        false,
                    ),
                );
                retained.push(summary);
                object.insert("nextOffset".to_owned(), json!(next));
                object.insert(
                    "operations".to_owned(),
                    operations[range]
                        .iter()
                        .map(|root| {
                            let root_summary = root.candidate();
                            let root = root.entry();
                            let reference = reference_for(&root_summary, root, &BTreeSet::new());
                            retained.push(root_summary);
                            json!({
                                "operation": root.operation_name,
                                "shape": root.operation_shape,
                                "description": root.description,
                                "resultDescription": root.result_description,
                                "capabilityId": root.id,
                                "candidateReference": reference.reference,
                            })
                        })
                        .collect(),
                );
            }
        }
        bound_metadata(&value, maximum_bytes, BROWSE_BYTES_EXCEEDED)?;
        let issued = (!retained.is_empty()).then(|| IssuedSearch {
            fence,
            search: Arc::new(AiCapabilityIndexSetSearchResult {
                index_set_fingerprint: indexes.fingerprint().to_owned(),
                candidates: retained,
            }),
            references,
        });
        session.record_browse(issued);
        Ok(value)
    }
}
