//! Loaded capability bindings and the roots resolved from them.

use std::sync::Arc;

use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AiApprovalRule, AiCapabilityIndexSet, AiCapabilityKind, AiRunId, AiSessionId, AiToolId,
    ProviderKind,
};

/// Opaque short-lived crate-owned loaded capability proof.
///
/// Fields are private and the type is not deserializable, so a host or model
/// cannot construct fingerprints, substitute a target, or change a run fence.
#[derive(Clone, Debug)]
pub struct AiLoadedCapabilityBinding {
    pub(super) nonce: Uuid,
    /// The model-facing `loadedReference`, fixed at load and kept when a
    /// hidden-only catalogue change refreshes the binding.
    pub(super) reference: String,
    /// [`visible_fingerprint`](super::fingerprints::visible_fingerprint) of the capability as this principal was shown
    /// it at load.
    pub(super) visible_fingerprint: String,
    pub(super) principal_reference_fingerprint: String,
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    /// The entry's reviewed approval rule at load. A session decides from it
    /// whether its bound rules reach a loaded generated mutation before any
    /// other check, so a refused mutation is an unknown reference to it.
    pub(super) approval: AiApprovalRule,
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
    /// Keep only the advertised roots when refreshing an inline description.
    pub(super) described_roots_only: bool,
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
}

pub(super) struct LoadedOperationSnapshot {
    pub(super) indexes: Arc<AiCapabilityIndexSet>,
    pub(super) loaded: AiLoadedCapabilityBinding,
}

/// The exact executable root a broker call resolved from a loaded binding.
pub(super) struct LoadedTarget {
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    /// Model-facing contract of the resolved root, which a continued page
    /// must share with its first page.
    pub(super) contract_fingerprint: String,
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
        self.reference.clone()
    }
}
