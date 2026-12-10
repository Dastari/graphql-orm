//! Single-use prompt input carrying optional resolved entity-reference payloads.

use std::time::Duration;

#[cfg(doc)]
use super::{AiGrokAcpProvider, AiGrokAcpRegistration, AiGrokAcpRunProcess};
use crate::{ModelInputBlock, ModelRequest};

/// The text of one admitted prompt, with what its entity references resolved
/// to for this one dispatch.
///
/// The value is built by [`AiGrokAcpProvider`] from the dispatch the
/// provider-call executor resolved for the run's current principal, and is
/// moved to [`AiGrokAcpRunProcess::prompt_dispatch`]. It is neither `Clone`
/// nor `Serialize` and its `Debug` output prints a block count only, so the
/// resolved text can be read exactly once, by consuming the value. It holds
/// resolved text only for a registration that opted in with
/// [`AiGrokAcpRegistration::with_resolved_entity_reference_delivery`], and
/// gives it up only until the registration's freshness bound, counted from
/// the start of resolution. It proves nothing about access or egress; those
/// were checked before it was built.
pub struct AiGrokAcpPromptInput {
    /// One entry per input block: the text to send when nothing resolved is
    /// sent, and the resolved text when the block is an entity reference
    /// that resolved.
    blocks: Vec<(String, Option<String>)>,
    /// The latest instant at which the write that carries resolved text may
    /// begin. `None` when the value holds no resolved text.
    write_deadline: Option<std::time::Instant>,
}

impl std::fmt::Debug for AiGrokAcpPromptInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiGrokAcpPromptInput")
            .field("blocks", &self.blocks.len())
            .finish_non_exhaustive()
    }
}

impl AiGrokAcpPromptInput {
    /// Builds the prompt from an already validated text/JSON request.
    ///
    /// `request` is the marker form of the dispatched request and
    /// `references` what its references resolved to. `delivery` is the
    /// registration's opt-in: without it nothing resolved is kept.
    pub(super) fn from_parts(
        request: ModelRequest,
        references: &crate::ModelDispatchReferences,
        delivery: Option<Duration>,
    ) -> Self {
        let write_deadline =
            delivery.and_then(|maximum_age| references.write_deadline(maximum_age));
        let blocks = request
            .input
            .into_iter()
            .map(|block| match block {
                ModelInputBlock::Text { text } => (text, None),
                ModelInputBlock::Json { value } => {
                    let wire = references.wire_json(&value);
                    let resolved = (write_deadline.is_some() && !std::ptr::eq(wire, &value))
                        .then(|| wire.to_string());
                    (value.to_string(), resolved)
                }
                _ => unreachable!("validated text only"),
            })
            .collect();
        Self {
            blocks,
            write_deadline,
        }
    }

    /// A value for wire-process tests.
    #[cfg(test)]
    pub(crate) fn for_test(
        blocks: Vec<(String, Option<String>)>,
        write_deadline: Option<std::time::Instant>,
    ) -> Self {
        Self {
            blocks,
            write_deadline,
        }
    }

    /// A copy of the prompt text with every entity reference as the
    /// unavailable marker. It holds no reference data.
    pub fn unavailable_text(&self) -> Vec<String> {
        self.blocks.iter().map(|(text, _)| text.clone()).collect()
    }

    /// Discards everything resolved and returns the prompt text with every
    /// entity reference as the unavailable marker. The result holds no
    /// reference data.
    pub fn into_unavailable_text(self) -> Vec<String> {
        self.blocks.into_iter().map(|(text, _)| text).collect()
    }

    /// Returns the prompt text for the one `session/prompt` write, and the
    /// instant by which that write must begin.
    ///
    /// Call this immediately before the write, when the process and session
    /// are ready. The text carries what each entity reference resolved to
    /// only if the freshness bound has not passed at the time of the call and
    /// `fits` accepts it; the second value is then `Some`. Otherwise every
    /// reference is the unavailable marker, which is the text the request was
    /// admitted with, and the second value is `None`.
    ///
    /// The returned instant bounds when the write may begin. The caller must
    /// compare it with the clock again after encoding the frame, after any
    /// wait for a shared writer, and immediately before the transport write
    /// starts, and send
    /// [`Self::unavailable_text`] (taken before this call) if it has passed.
    /// A write that has started may complete. If it is still in progress at
    /// that instant the caller must stop it, fail the turn, never write to
    /// that transport again (not even `session/cancel`), and have the process
    /// tree killed, so that no remainder of the frame is delivered.
    ///
    /// `fits` is asked at most once whether the resolved text is within the
    /// bounds the process enforces on a prompt and on its frame. It must not
    /// keep what it is shown. Use the returned text for the one transport
    /// write and drop it.
    pub fn into_wire_text(
        self,
        fits: impl FnOnce(&[String]) -> bool,
    ) -> (Vec<String>, Option<std::time::Instant>) {
        let deadline = self
            .write_deadline
            .filter(|deadline| std::time::Instant::now() < *deadline)
            .filter(|_| self.blocks.iter().any(|(_, resolved)| resolved.is_some()));
        let Some(deadline) = deadline else {
            return (self.into_unavailable_text(), None);
        };
        let (unavailable, wire): (Vec<String>, Vec<String>) = self
            .blocks
            .into_iter()
            .map(|(text, resolved)| match resolved {
                Some(resolved) => (text, resolved),
                None => (text.clone(), text),
            })
            .unzip();
        if fits(&wire) {
            (wire, Some(deadline))
        } else {
            (unavailable, None)
        }
    }
}
