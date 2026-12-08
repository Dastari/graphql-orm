//! Core entity-reference constants, input/notice/use types, limits, and resolver trait.

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, InputObject, SimpleObject};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{AiError, AiScope, ModelInputBlock};

/// Fixed bytes the egress estimator reserves for every entity-reference
/// block, on top of the block's own reservation, for the envelope a resolved
/// reference or the unavailable marker adds around the data.
pub const AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES: u64 = 512;
/// Largest per-block reservation the estimator honours.
pub(super) const MAXIMUM_BLOCK_RESERVED_BYTES: u64 = 1024 * 1024;

/// Longest time a local-process provider registration may allow between the
/// resolution of a dispatch's entity references and the moment the one write
/// that delivers them to the process may begin.
pub const AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE: std::time::Duration =
    std::time::Duration::from_secs(60);

/// Message-block kind of a stored entity-reference handle.
pub const AI_ENTITY_REFERENCE_BLOCK_KIND: &str = "entity_reference";
/// Provenance tag carried by every resolved reference.
pub const AI_ENTITY_REFERENCE_PROVENANCE: &str = "server_resolved_entity_reference";

/// `type` member of every entity-reference model-input envelope.
///
/// The value is reserved. A JSON input block whose `type` is this value is
/// treated as an entity reference wherever provider input is stored, hashed
/// or replayed, and is reduced to its handle there.
pub const AI_ENTITY_REFERENCE_MODEL_BLOCK_TYPE: &str = "entity_reference";

/// Hard ceiling on references per message, whatever a registry configures.
pub(crate) const MAXIMUM_ENTITY_REFERENCES: usize = 64;
pub(super) const MAXIMUM_KIND_BYTES: usize = 64;
pub(super) const MAXIMUM_REGISTERED_KINDS: usize = 256;

/// Most blocks one user message can hold: its text plus every reference.
pub(crate) const MAXIMUM_USER_MESSAGE_BLOCKS: i64 = MAXIMUM_ENTITY_REFERENCES as i64 + 1;

/// One structured reference a sender attached to a message.
///
/// The value proves nothing. It names a host entity the sender would like the
/// model to see; the host decides, for the principal current at each use,
/// whether any data is produced.
#[derive(Clone, Debug, InputObject, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiEntityReferenceInput {
    /// Host-registered reference kind.
    pub kind: String,
    /// Host-defined opaque identifier within that kind.
    pub id: String,
}

/// Why a reference produced no data when its message was submitted.
///
/// A notice describes that one moment. The reference is stored either way and
/// is resolved again at every later use.
#[derive(Clone, Copy, Debug, Enum, PartialEq, Eq)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiEntityReferenceNoticeCode {
    /// The host produced no data. This one code covers an entity that does
    /// not exist, one the sender may not read, and a resolver failure, so it
    /// never reveals whether the entity exists.
    Unavailable,
    /// The sender may read the entity, but its resolved data exceeded the
    /// configured byte limit and was dropped.
    TooLarge,
}

/// Typed notice for one reference that produced no data at submission.
#[derive(Clone, Debug, SimpleObject, PartialEq, Eq)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiEntityReferenceNotice {
    /// Zero-based position of the reference in the submitted list.
    pub reference_index: i32,
    /// Submitted kind.
    pub kind: String,
    /// Submitted identifier.
    pub id: String,
    /// Why no data was produced.
    pub code: AiEntityReferenceNoticeCode,
}

/// Data a host resolved for one reference.
///
/// Constructing this value asserts that the host evaluated its current read
/// policy (row policies, field policies and scopes) for the supplied principal
/// and that `data` is what that principal may read now. The value is used once
/// and never stored. It does not authorize provider egress; a resolved
/// reference is one more data source that needs an egress manifest.
///
/// The type is deliberately neither `Clone` nor `Serialize`, and its `Debug`
/// output never contains the data.
pub struct AiResolvedEntityReference {
    data: Value,
}

impl std::fmt::Debug for AiResolvedEntityReference {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiResolvedEntityReference")
            .field("data", &"<redacted>")
            .finish()
    }
}

impl AiResolvedEntityReference {
    /// Wraps host-resolved JSON data.
    pub const fn new(data: Value) -> Self {
        Self { data }
    }

    /// Returns the resolved data.
    pub const fn data(&self) -> &Value {
        &self.data
    }

    /// Consumes the wrapper and returns its resolved data for sibling submodules.
    pub(super) fn into_data(self) -> Value {
        self.data
    }
}

/// Host hook that resolves one reference for the current principal.
///
/// The hook is called when a message is submitted and again at every later
/// use of a stored reference (each transcript read and each provider
/// dispatch, including retries and continuations), each time with the
/// principal acting then. It
/// must evaluate current authority on every call and must not cache a past
/// answer for a principal.
#[async_trait]
pub trait AiEntityReferenceResolver: Send + Sync {
    /// Resolves `reference` under the host's read policy for `principal`.
    ///
    /// Return `Ok(None)` both when the entity does not exist and when the
    /// principal may not read it. The service also treats an error as "no
    /// data", so neither outcome can be told apart by the sender.
    ///
    /// # Errors
    ///
    /// Any error is recorded as [`AiEntityReferenceNoticeCode::Unavailable`];
    /// it never fails the message and is never shown to the sender.
    async fn resolve(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        reference: &AiEntityReferenceInput,
    ) -> Result<Option<AiResolvedEntityReference>, AiError>;
}

/// Bounds applied to the references of one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiEntityReferenceLimits {
    maximum_references: usize,
    maximum_id_bytes: usize,
    maximum_resolved_bytes: usize,
    maximum_total_resolved_bytes: usize,
    maximum_resolutions_per_use: usize,
}

impl Default for AiEntityReferenceLimits {
    fn default() -> Self {
        Self {
            maximum_references: 8,
            maximum_id_bytes: 256,
            maximum_resolved_bytes: 16 * 1024,
            maximum_total_resolved_bytes: 64 * 1024,
            maximum_resolutions_per_use: 16,
        }
    }
}

impl AiEntityReferenceLimits {
    /// Creates validated limits.
    ///
    /// `maximum_resolved_bytes` bounds the data of one reference and
    /// `maximum_total_resolved_bytes` the sum over one use (one submission,
    /// one transcript page or one provider request). Both are measured on the
    /// form a provider adapter sends: the data serialized as JSON and then
    /// embedded in a JSON string, so every `"` and `\` counts twice. The
    /// per-reference bound is also the number of bytes the egress estimator
    /// reserves for each reference block of a provider request, so it enters
    /// the sealed egress manifest and budget estimate of every turn that
    /// carries the reference. The number of
    /// references resolved in one use keeps its default of 16; change it with
    /// [`Self::with_maximum_resolutions_per_use`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when a limit is zero, the
    /// count exceeds 64, an identifier may exceed 1,024 bytes, the per-message
    /// total is smaller than the per-reference limit, or the total exceeds
    /// 1 MiB.
    pub fn new(
        maximum_references: usize,
        maximum_id_bytes: usize,
        maximum_resolved_bytes: usize,
        maximum_total_resolved_bytes: usize,
    ) -> Result<Self, AiError> {
        if maximum_references == 0
            || maximum_references > MAXIMUM_ENTITY_REFERENCES
            || maximum_id_bytes == 0
            || maximum_id_bytes > 1024
            || maximum_resolved_bytes == 0
            || maximum_total_resolved_bytes < maximum_resolved_bytes
            || maximum_total_resolved_bytes > 1024 * 1024
        {
            return Err(AiError::InvalidConfiguration(
                "invalid entity reference limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_references,
            maximum_id_bytes,
            maximum_resolved_bytes,
            maximum_total_resolved_bytes,
            maximum_resolutions_per_use: Self::default().maximum_resolutions_per_use,
        })
    }

    /// Caps how many stored references one use may resolve.
    ///
    /// A transcript page or a provider request calls the host hook at most
    /// this many times. A provider request counts each distinct reference of
    /// its replayed history and current input once. References beyond the cap
    /// are not resolved and are reported as unavailable, exactly like a denied
    /// reference.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for zero or more than 256.
    pub fn with_maximum_resolutions_per_use(mut self, maximum: usize) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum) {
            return Err(AiError::InvalidConfiguration(
                "invalid entity reference limits".to_owned(),
            ));
        }
        self.maximum_resolutions_per_use = maximum;
        Ok(self)
    }

    /// Maximum stored references resolved in one use.
    pub const fn maximum_resolutions_per_use(&self) -> usize {
        self.maximum_resolutions_per_use
    }

    /// Maximum references accepted on one message.
    pub const fn maximum_references(&self) -> usize {
        self.maximum_references
    }

    /// Maximum UTF-8 bytes of one reference identifier.
    pub const fn maximum_id_bytes(&self) -> usize {
        self.maximum_id_bytes
    }

    /// Maximum serialized bytes of one reference's resolved data.
    pub const fn maximum_resolved_bytes(&self) -> usize {
        self.maximum_resolved_bytes
    }

    /// Maximum serialized bytes of all resolved data in one use.
    pub const fn maximum_total_resolved_bytes(&self) -> usize {
        self.maximum_total_resolved_bytes
    }
}

/// Result of resolving one reference once. Not `Clone`; `Debug` is redacted.
pub(crate) enum AiEntityReferenceOutcome {
    Resolved { data: Value },
    Unavailable,
    TooLarge,
}

impl std::fmt::Debug for AiEntityReferenceOutcome {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Resolved { .. } => "Resolved(<redacted>)",
            Self::Unavailable => "Unavailable",
            Self::TooLarge => "TooLarge",
        })
    }
}

impl AiEntityReferenceOutcome {
    /// The notice a submission reports for this outcome, if any.
    pub(crate) const fn notice_code(&self) -> Option<AiEntityReferenceNoticeCode> {
        match self {
            Self::Resolved { .. } => None,
            Self::Unavailable => Some(AiEntityReferenceNoticeCode::Unavailable),
            Self::TooLarge => Some(AiEntityReferenceNoticeCode::TooLarge),
        }
    }
}

/// One reference as it stands for one use, for one principal.
///
/// The value is produced by
/// [`AiEntityReferenceRegistry::resolve_for_use`](super::AiEntityReferenceRegistry::resolve_for_use)
/// and must not be stored: it reflects the authority of the principal it was
/// resolved for, at that moment. It is neither `Clone` nor `Serialize`, and
/// its `Debug` output names the handle and whether data is present, never the
/// data.
pub struct AiEntityReferenceUse {
    reference: AiEntityReferenceInput,
    data: Option<Value>,
}

impl std::fmt::Debug for AiEntityReferenceUse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiEntityReferenceUse")
            .field("reference", &self.reference)
            .field("available", &self.data.is_some())
            .finish_non_exhaustive()
    }
}

impl AiEntityReferenceUse {
    /// Constructs a per-use resolution result for sibling submodules.
    pub(super) const fn new(reference: AiEntityReferenceInput, data: Option<Value>) -> Self {
        Self { reference, data }
    }

    /// A reference that produced no data.
    pub(crate) const fn unavailable(reference: AiEntityReferenceInput) -> Self {
        Self {
            reference,
            data: None,
        }
    }

    /// The stored handle.
    pub const fn reference(&self) -> &AiEntityReferenceInput {
        &self.reference
    }

    /// Data the current principal may read, if any.
    pub const fn data(&self) -> Option<&Value> {
        self.data.as_ref()
    }

    /// Whether the reference resolved for the current principal.
    pub const fn is_available(&self) -> bool {
        self.data.is_some()
    }

    /// Content shown to a client reading the transcript.
    ///
    /// An unavailable reference is always exactly
    /// `{"reference": {"kind", "id"}, "status": "unavailable"}`. A missing,
    /// denied, revoked, failed, oversized or over-cap reference all produce
    /// that one value.
    pub fn view_content(&self) -> Value {
        let named = json!({"kind": self.reference.kind, "id": self.reference.id});
        match &self.data {
            Some(data) => json!({
                "reference": named,
                "status": "resolved",
                "provenance": AI_ENTITY_REFERENCE_PROVENANCE,
                "data": data,
            }),
            None => json!({"reference": named, "status": "unavailable"}),
        }
    }
}

/// Model input for the entity references of one message.
///
/// The blocks are handles. They carry no data and are safe to clone, store
/// and log; the provider-call executor resolves them at dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct AiMessageEntityReferenceInput {
    /// Message that carries the references.
    pub message_id: uuid::Uuid,
    /// One handle block per stored reference, in submission order.
    pub blocks: Vec<ModelInputBlock>,
}
