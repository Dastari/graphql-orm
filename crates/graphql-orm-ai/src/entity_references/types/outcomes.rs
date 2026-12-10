//! Per-use resolution outcomes and redacted transcript/use views.

use serde_json::{Value, json};

use super::constants::AI_ENTITY_REFERENCE_PROVENANCE;
use super::input::{AiEntityReferenceInput, AiEntityReferenceNoticeCode};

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
/// [`AiEntityReferenceRegistry::resolve_for_use`](super::super::AiEntityReferenceRegistry::resolve_for_use)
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
    pub(in crate::entity_references) const fn new(
        reference: AiEntityReferenceInput,
        data: Option<Value>,
    ) -> Self {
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
