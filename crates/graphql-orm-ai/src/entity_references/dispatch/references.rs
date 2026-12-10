use serde_json::Value;

#[cfg(doc)]
use crate::ModelInputBlock;

use super::super::envelopes::anonymous_unavailable_wire_envelope;
use super::super::handles::stored_handle;
use super::super::is_entity_reference_envelope;
use super::super::types::AiEntityReferenceInput;

/// What the references of one provider request resolved to, for one dispatch.
///
/// This is the only value that holds resolved reference data on the way to a
/// provider. It is neither `Clone` nor `Serialize`, its `Debug` output is
/// redacted, and it lives for one provider call: the executor builds it from
/// the run's freshly rehydrated principal immediately before the request is
/// sent, and the adapter drops it when the call ends. A retry, a tool
/// continuation, a resumed or recovered run each build a new one, so nothing
/// resolved earlier can be sent again.
pub struct ModelDispatchReferences {
    entries: Vec<(AiEntityReferenceInput, Value)>,
    anonymous: Value,
    /// Taken immediately before the first host hook call of this dispatch.
    resolved_at: std::time::Instant,
    /// Whether any entry carries resolved data, as opposed to a marker.
    holds_resolved_data: bool,
}

impl std::fmt::Debug for ModelDispatchReferences {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelDispatchReferences")
            .field("references", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl ModelDispatchReferences {
    pub(super) fn new(
        entries: Vec<(AiEntityReferenceInput, Value)>,
        resolved_at: std::time::Instant,
        holds_resolved_data: bool,
    ) -> Self {
        Self {
            entries,
            anonymous: anonymous_unavailable_wire_envelope(),
            resolved_at,
            holds_resolved_data,
        }
    }

    /// An empty table, for building a request body that is validated and
    /// never sent. A handle looked up in it yields the bare marker.
    #[allow(dead_code)]
    pub(crate) fn withheld() -> Self {
        Self {
            entries: Vec::new(),
            anonymous: anonymous_unavailable_wire_envelope(),
            resolved_at: std::time::Instant::now(),
            holds_resolved_data: false,
        }
    }

    /// The instant by which the one transport write that carries this
    /// dispatch's resolved data must begin, for an adapter that may start
    /// sending it for at most `maximum_age` after resolution.
    ///
    /// The age is counted from the moment the executor started resolving,
    /// before the first host hook call, so it also covers the resolution
    /// itself. `None` means the value holds no resolved data: every reference
    /// is already the unavailable marker and no deadline applies.
    ///
    /// The instant bounds when the write may begin. An adapter that does not
    /// write at once (one that launches, resumes or queues for a local
    /// process first) must compare it with the current time after encoding
    /// and immediately before its write starts, and send the marker form if
    /// it has passed. A write that has started may complete. If it is still
    /// in progress at this instant the adapter must stop it, fail the turn,
    /// and never write through that writer again, so that no remainder of
    /// the frame can be flushed later.
    pub fn write_deadline(&self, maximum_age: std::time::Duration) -> Option<std::time::Instant> {
        self.holds_resolved_data
            .then(|| self.resolved_at.checked_add(maximum_age))
            .flatten()
    }

    /// Returns the JSON an adapter must send for one JSON input value.
    ///
    /// Call this for the `value` of every [`ModelInputBlock::Json`] an
    /// adapter serializes, in the current input and in the replayed user
    /// messages of a stateless continuation. A value that is not an
    /// entity-reference handle is returned unchanged. A handle is replaced by
    /// what it resolved to for this dispatch: the provenance-tagged resolved
    /// envelope, or the fixed unavailable marker.
    ///
    /// The returned value must be used for this one transport write. Do not
    /// clone it into anything that is stored, logged or retried.
    pub fn wire_json<'a>(&'a self, value: &'a Value) -> &'a Value {
        if !is_entity_reference_envelope(value) {
            return value;
        }
        stored_handle(value)
            .and_then(|reference| {
                self.entries
                    .iter()
                    .find(|(candidate, _)| *candidate == reference)
            })
            .map_or(&self.anonymous, |(_, wire)| wire)
    }

    #[cfg(all(
        test,
        any(
            feature = "provider-openai-core",
            feature = "provider-anthropic-core",
            feature = "provider-ollama-core",
            feature = "provider-chat-completions-core"
        )
    ))]
    pub(super) fn set_resolved_at_for_test(&mut self, resolved_at: std::time::Instant) {
        self.resolved_at = resolved_at;
    }
}
