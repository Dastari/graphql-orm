//! Single-use prompt input carrying optional resolved entity-reference payloads.

use std::time::Duration;

#[cfg(doc)]
use super::{AiClaudeCodeProvider, AiClaudeCodeRegistration, AiClaudeCodeRunProcess};
use crate::{ModelInputBlock, ModelRequest};

/// The text of one admitted Claude Code prompt, with what its entity
/// references resolved to for this one dispatch.
///
/// Built by [`AiClaudeCodeProvider`] from the dispatch the provider-call
/// executor resolved for the run's current principal, and moved to
/// [`AiClaudeCodeRunProcess::prompt_dispatch`]. Neither `Clone` nor
/// `Serialize`, and its `Debug` prints only the block count so resolved text
/// is read at most once by consuming this value. Holds resolved text only for
/// a registration that opted in with
/// [`AiClaudeCodeRegistration::with_resolved_entity_reference_delivery`].
pub struct AiClaudeCodePromptInput {
    blocks: Vec<(String, Option<String>)>,
    write_deadline: Option<std::time::Instant>,
}

impl std::fmt::Debug for AiClaudeCodePromptInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClaudeCodePromptInput")
            .field("blocks", &self.blocks.len())
            .finish_non_exhaustive()
    }
}

impl AiClaudeCodePromptInput {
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
                _ => unreachable!("validated text/json input only"),
            })
            .collect();
        Self {
            blocks,
            write_deadline,
        }
    }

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
    /// unavailable marker. Holds no resolved reference data.
    pub fn unavailable_text(&self) -> Vec<String> {
        self.blocks.iter().map(|(text, _)| text.clone()).collect()
    }

    /// Discards resolved data and returns the marker-only prompt text.
    pub fn into_unavailable_text(self) -> Vec<String> {
        self.blocks.into_iter().map(|(text, _)| text).collect()
    }

    /// Returns the prompt text for the one `user` frame write and the instant
    /// by which that write must begin.
    ///
    /// Call immediately before the transport write. Carries resolved text only
    /// if the freshness bound has not passed and `fits` accepts the encoded
    /// candidate; otherwise returns the unavailable-marker text with `None`.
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
