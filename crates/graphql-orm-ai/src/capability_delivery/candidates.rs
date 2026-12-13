//! Model-facing candidates and the references issued for them.

use std::sync::Arc;

use agql_auth::PrincipalReference;
use serde_json::json;
use uuid::Uuid;

use super::arguments::BrowseLevel;
use super::constants::AI_CAPABILITY_BROKER_VERSION;
use super::fingerprints::{hash_json, principal_reference_fingerprint};
use super::session_binding::AiCapabilityRunBinding;
use crate::{AiCapabilityIndexSetSearchResult, AiToolId};

/// The page of a browse that lists nothing: identical for an unknown
/// filter, a filter policy denies and a browse over the work bound.
pub(super) fn empty_browse_page(level: BrowseLevel) -> serde_json::Value {
    match level {
        BrowseLevel::Namespaces => json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "level": "namespaces",
            "nextOffset": null,
            "namespaces": [],
        }),
        BrowseLevel::Capabilities => json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "level": "capabilities",
            "nextOffset": null,
            "capabilities": [],
        }),
        BrowseLevel::Operations => json!({
            "version": AI_CAPABILITY_BROKER_VERSION,
            "level": "operations",
            "nextOffset": null,
            "capability": null,
            "operations": [],
        }),
    }
}

/// Model-facing fixed-broker candidate of discover or browse: the
/// admitted candidate's metadata with an opaque `candidateReference`, never
/// an index or entry fingerprint, and the entity's operation list only where
/// `with_operations` asks for it.
pub(super) fn fixed_candidate_value(
    candidate: &crate::AiCapabilitySearchCandidate,
    reference: &CandidateReference,
    with_operations: bool,
) -> serde_json::Value {
    let mut value = candidate_value(candidate);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "candidateReference".to_owned(),
            json!(reference.reference.as_str()),
        );
        if !with_operations {
            object.remove("operations");
        }
    }
    value
}

/// One opaque candidate reference a discover or browse call issued: the
/// model-facing reference, the capability it names and the
/// [`visible_fingerprint`](super::fingerprints::visible_fingerprint) of that candidate as it was shown.
#[derive(Clone, Debug)]
pub(super) struct CandidateReference {
    pub(super) reference: String,
    capability_id: AiToolId,
    pub(super) visible_fingerprint: String,
}

impl CandidateReference {
    /// A fresh random reference to `candidate`, shown as
    /// `visible_fingerprint` describes. The reference hashes no index, entry
    /// or policy fingerprint, so nothing about entries the principal may not
    /// see enters it.
    pub(super) fn issue(
        candidate: &crate::AiCapabilitySearchCandidate,
        visible_fingerprint: String,
    ) -> Self {
        Self {
            reference: hash_json(&json!({
                "version": 1,
                "nonce": Uuid::new_v4(),
                "capability": candidate.id,
            })),
            capability_id: candidate.id.clone(),
            visible_fingerprint,
        }
    }
}

/// One discover or browse result a run was given: the exact search snapshot
/// the model was shown, the fence of the run it was issued to, and the
/// references it issued. A reference resolves only against this snapshot,
/// and only while it is retained.
#[derive(Clone, Debug)]
pub(super) struct IssuedSearch {
    pub(super) fence: String,
    pub(super) search: Arc<AiCapabilityIndexSetSearchResult>,
    pub(super) references: Vec<CandidateReference>,
}

impl IssuedSearch {
    pub(super) fn resolve(
        &self,
        capability_id: &AiToolId,
        reference: &str,
        fence: &str,
    ) -> Option<(Arc<AiCapabilityIndexSetSearchResult>, String)> {
        if self.fence != fence {
            return None;
        }
        self.references
            .iter()
            .find(|issued| issued.reference == reference && &issued.capability_id == capability_id)
            .map(|issued| (Arc::clone(&self.search), issued.visible_fingerprint.clone()))
    }
}

/// Fence of one candidate reference: the principal reference and the
/// session, run, attempt and provider session it was issued to. A reference
/// presented under any other binding, through a reused or cloned session or
/// the discovery cache, resolves nothing.
pub(super) fn candidate_reference_fence(
    principal_reference: &PrincipalReference,
    run: &AiCapabilityRunBinding,
) -> String {
    hash_json(&json!({
        "version": 1,
        "principal": principal_reference_fingerprint(principal_reference),
        "session": run.session_id,
        "run": run.run_id,
        "attempt": run.attempt_id,
        "provider": run.provider_kind,
        "providerSession": run.provider_session_fingerprint,
    }))
}

pub(super) fn candidate_value(candidate: &crate::AiCapabilitySearchCandidate) -> serde_json::Value {
    let mut value = json!({
        "capabilityId": candidate.id.as_str(),
        "kind": candidate.kind,
        "name": candidate.name,
        "description": candidate.description,
        "namespace": candidate.namespace,
        "entity": candidate.entity_name,
        "operation": candidate.operation_name,
        "shape": candidate.operation_shape,
    });
    if !candidate.operations.is_empty()
        && let Some(object) = value.as_object_mut()
    {
        object.remove("operation");
        object.insert(
            "operations".to_owned(),
            candidate
                .operations
                .iter()
                .map(|operation| {
                    json!({"operation": operation.operation_name, "shape": operation.operation_shape})
                })
                .collect(),
        );
    }
    value
}
