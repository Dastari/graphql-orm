//! Provider session bindings, run fences, loaded capability proofs, and canonical hashing helpers.

use std::collections::BTreeSet;

use agql_auth::PrincipalReference;
use serde_json::json;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AiCapabilityIndexSet, AiCapabilityIndexSetSearchResult, AiCapabilityKind, AiError, AiRunId,
    AiSessionId, AiToolId, ModelReasoningEffort, ProviderKind,
};

#[cfg(doc)]
use super::AI_CAPABILITY_STALE;
use super::limits::{AI_CAPABILITY_BROKER_VERSION, AiCapabilityDeliveryMode};

/// Execution-relevant retained provider-session definition binding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiProviderCapabilitySessionBinding {
    /// Selected delivery mode.
    delivery_mode: AiCapabilityDeliveryMode,
    /// Canonical capability-index-set fingerprint for catalogue-derived
    /// modes; `None` for the fixed broker.
    capability_index_fingerprint: Option<String>,
    /// Stable fingerprints of frozen static bootstrap tools.
    static_bootstrap_tool_fingerprints: BTreeSet<String>,
    /// Reviewed provider projection algorithm version.
    provider_projection_version: String,
    /// Exact model.
    model: String,
    /// Exact reasoning effort, including `Unspecified`.
    reasoning_effort: ModelReasoningEffort,
    /// Persisted provider registration identity.
    registration_identity: String,
    /// Complete session-definition fingerprint.
    fingerprint: String,
}

impl AiProviderCapabilitySessionBinding {
    /// Creates one immutable provider-session binding.
    ///
    /// `EagerExact`, `ProviderDeferred` and `ClientDeferred` definitions are
    /// derived from the catalogue, so their binding includes
    /// `capability_index_fingerprint` and rotates when the catalogue changes.
    ///
    /// A `FixedBroker` binding covers the broker protocol version
    /// ([`AI_CAPABILITY_BROKER_VERSION`]), the static bootstrap surface, the
    /// delivery mode and the provider identity only. The supplied index
    /// fingerprint is validated and then dropped: it is neither stored nor
    /// hashed, so a schema or catalogue change keeps the retained session.
    /// Describe and execute remain authoritative: each revalidates the current
    /// index, schema, entry and policy fingerprints and refuses a drifted
    /// selection with the recoverable [`AI_CAPABILITY_STALE`] outcome.
    ///
    /// # Errors
    ///
    /// Rejects missing, unbounded, or control-character-bearing values and more
    /// than 128 static bootstrap fingerprints. Provider-specific definition and
    /// byte limits still apply independently to the complete projected surface.
    pub fn new(
        delivery_mode: AiCapabilityDeliveryMode,
        capability_index_fingerprint: impl Into<String>,
        static_bootstrap_tool_fingerprints: BTreeSet<String>,
        provider_projection_version: impl Into<String>,
        model: impl Into<String>,
        reasoning_effort: ModelReasoningEffort,
        registration_identity: impl Into<String>,
    ) -> Result<Self, AiError> {
        let capability_index_fingerprint = capability_index_fingerprint.into();
        let provider_projection_version = provider_projection_version.into();
        let model = model.into();
        let registration_identity = registration_identity.into();
        for value in [provider_projection_version.as_str(), model.as_str()] {
            if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
                return Err(AiError::InvalidConfiguration(
                    "provider capability session binding is invalid".to_owned(),
                ));
            }
        }
        if !crate::valid_sha256(&capability_index_fingerprint)
            || !crate::valid_sha256(&registration_identity)
            || static_bootstrap_tool_fingerprints.len() > 128
            || static_bootstrap_tool_fingerprints
                .iter()
                .any(|value| !crate::valid_sha256(value))
        {
            return Err(AiError::InvalidConfiguration(
                "provider bootstrap tool binding is invalid".to_owned(),
            ));
        }
        let (capability_index_fingerprint, fingerprint) =
            if delivery_mode == AiCapabilityDeliveryMode::FixedBroker {
                let fingerprint = hash_json(&json!({
                    "version": 2,
                    "delivery_mode": delivery_mode,
                    "broker_version": AI_CAPABILITY_BROKER_VERSION,
                    "static_bootstrap_tool_fingerprints": static_bootstrap_tool_fingerprints,
                    "provider_projection_version": provider_projection_version,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                    "registration_identity": registration_identity,
                }));
                (None, fingerprint)
            } else {
                let fingerprint = hash_json(&json!({
                    "version": 1,
                    "delivery_mode": delivery_mode,
                    "capability_index_fingerprint": capability_index_fingerprint,
                    "static_bootstrap_tool_fingerprints": static_bootstrap_tool_fingerprints,
                    "provider_projection_version": provider_projection_version,
                    "model": model,
                    "reasoning_effort": reasoning_effort,
                    "registration_identity": registration_identity,
                }));
                (Some(capability_index_fingerprint), fingerprint)
            };
        Ok(Self {
            delivery_mode,
            capability_index_fingerprint,
            static_bootstrap_tool_fingerprints,
            provider_projection_version,
            model,
            reasoning_effort,
            registration_identity,
            fingerprint,
        })
    }

    /// Coordinator-selected delivery mode.
    pub const fn delivery_mode(&self) -> AiCapabilityDeliveryMode {
        self.delivery_mode
    }

    /// Exact canonical capability-index-set fingerprint bound into a
    /// catalogue-derived delivery mode.
    ///
    /// Returns `None` for [`AiCapabilityDeliveryMode::FixedBroker`], whose
    /// binding does not depend on the catalogue.
    pub fn capability_index_fingerprint(&self) -> Option<&str> {
        self.capability_index_fingerprint.as_deref()
    }

    /// Exact canonical capability-index-set fingerprint.
    ///
    /// This is the explicit multi-target name for
    /// [`Self::capability_index_fingerprint`].
    pub fn capability_index_set_fingerprint(&self) -> Option<&str> {
        self.capability_index_fingerprint.as_deref()
    }

    /// Exact frozen static bootstrap tool fingerprints.
    pub fn static_bootstrap_tool_fingerprints(&self) -> &BTreeSet<String> {
        &self.static_bootstrap_tool_fingerprints
    }

    /// Reviewed provider projection algorithm version.
    pub fn provider_projection_version(&self) -> &str {
        &self.provider_projection_version
    }

    /// Exact model bound into the retained session.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Exact reasoning effort bound into the retained session.
    pub const fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.reasoning_effort
    }

    /// Immutable provider registration identity incorporated into this binding.
    pub fn registration_identity(&self) -> &str {
        &self.registration_identity
    }

    /// Complete immutable binding fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

/// Exact run fence supplied when loading or executing one discovered entry.
#[derive(Clone, Debug)]
pub struct AiCapabilityRunBinding {
    /// Session identifier.
    pub session_id: AiSessionId,
    /// Run identifier.
    pub run_id: AiRunId,
    /// Exact attempt identifier.
    pub attempt_id: Uuid,
    /// Monotonic lease generation.
    pub lease_generation: i64,
    /// Provider family.
    pub provider_kind: ProviderKind,
    /// Exact provider capability-session fingerprint.
    pub provider_session_fingerprint: String,
}

/// Opaque short-lived crate-owned loaded capability proof.
///
/// Fields are private and the type is not deserializable, so a host or model
/// cannot construct fingerprints, substitute a target, or change a run fence.
#[derive(Clone, Debug)]
pub struct AiLoadedCapabilityBinding {
    pub(super) nonce: Uuid,
    pub(super) principal_reference_fingerprint: String,
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    pub(super) entry_fingerprint: String,
    pub(super) index_set_fingerprint: String,
    pub(super) index_fingerprint: String,
    pub(super) schema_fingerprint: String,
    pub(super) semantic_catalogue_fingerprint: String,
    pub(super) target_policy_fingerprint: String,
    pub(super) policy_fingerprint: String,
    pub(super) session_id: AiSessionId,
    pub(super) run_id: AiRunId,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: ProviderKind,
    pub(super) provider_session_fingerprint: String,
    pub(super) expires_at: OffsetDateTime,
    /// Operations of an entity capability current host policy admitted at
    /// load, in operation-name order. Empty for every other kind.
    pub(super) operations: Vec<AiLoadedCapabilityOperation>,
    /// For a root an entity capability groups, the host-policy fingerprint
    /// of the entity entry, which is decided at load and again at execute.
    pub(super) entity_policy_fingerprint: Option<String>,
}

/// One operation of a loaded entity capability, as admitted at load.
#[derive(Clone, Debug)]
pub(super) struct AiLoadedCapabilityOperation {
    pub(super) operation_name: String,
    pub(super) capability_id: AiToolId,
    pub(super) capability_fingerprint: String,
    pub(super) entry_fingerprint: String,
    pub(super) policy_fingerprint: String,
}

/// The exact executable root a broker call resolved from a loaded binding.
pub(super) struct LoadedTarget {
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    pub(super) operation_name: String,
}

impl AiLoadedCapabilityBinding {
    /// Operations of a loaded entity capability that current host policy
    /// admitted at load, in operation-name order. Empty for every other kind.
    pub fn operation_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.operations
            .iter()
            .map(|operation| operation.operation_name.as_str())
    }

    /// Stable capability ID carried to the ordinary durable tool broker.
    pub fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Exact loaded capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Opaque non-authoritative audit reference.
    pub fn audit_reference(&self) -> String {
        hash_json(&json!({
            "version": 1,
            "nonce": self.nonce,
            "entry": self.entry_fingerprint,
            "run": self.run_id,
            "attempt": self.attempt_id,
        }))
    }
}

pub(super) fn verify_search_binding(
    indexes: &AiCapabilityIndexSet,
    search: &AiCapabilityIndexSetSearchResult,
) -> Result<(), AiError> {
    if search.index_set_fingerprint != indexes.fingerprint() {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn valid_binding_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

// Discovery metadata is reusable across freshly admitted work deadlines. Every
// other principal binding remains part of the cache key. Loaded execution handles
// deliberately retain the complete reference fingerprint, including its deadline.
pub(super) fn discovery_reference_fingerprint(reference: &PrincipalReference) -> String {
    let mut identity = reference.clone();
    identity.expires_at = None;
    principal_reference_fingerprint(&identity)
}

pub(super) fn principal_reference_fingerprint(reference: &PrincipalReference) -> String {
    let encoded = serde_json::to_vec(reference)
        .expect("PrincipalReference contains only serializable safe reference values");
    hex::encode(Sha256::digest(encoded))
}

pub(super) fn hash_json(value: &serde_json::Value) -> String {
    let encoded = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(Sha256::digest(encoded))
}

impl AiCapabilityRunBinding {
    /// Builds one exact broker run fence from a renewed run lease.
    ///
    /// The provider capability-session binding supplies the fingerprint, so a
    /// delivery-mode, index, bootstrap-tool, projection, model, or reasoning
    /// change invalidates every loaded binding taken under the previous
    /// binding rather than silently reusing it.
    pub fn from_lease(
        lease: &crate::AiRunLease,
        provider_kind: ProviderKind,
        session_binding: &AiProviderCapabilitySessionBinding,
    ) -> Self {
        Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind,
            provider_session_fingerprint: session_binding.fingerprint().to_owned(),
        }
    }
}
