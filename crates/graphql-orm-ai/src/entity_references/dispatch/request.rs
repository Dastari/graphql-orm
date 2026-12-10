use crate::{ModelContinuation, ModelConversationMessage, ModelInputBlock, ModelRequest};

use super::super::entity_reference_unavailable_marker;
use super::references::ModelDispatchReferences;

/// One provider request as it is dispatched.
///
/// The value pairs the handle-only [`ModelRequest`] with the
/// [`ModelDispatchReferences`] resolved for this one dispatch. It crosses the
/// [`crate::AiProvider`] boundary in place of `ModelRequest`. It is neither
/// `Clone` nor `Serialize`, and its `Debug` output shows the handle-only
/// request and a count, never resolved data.
///
/// Only the provider-call executor and the background-submission service
/// build a resolved value, each immediately before the transport call and
/// with the principal rehydrated for that call. Every other way to obtain one
/// ([`Self::withholding`], `From<ModelRequest>`) resolves nothing: each
/// reference is sent as the unavailable marker.
pub struct ModelDispatchRequest {
    request: ModelRequest,
    references: ModelDispatchReferences,
}

impl std::fmt::Debug for ModelDispatchRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelDispatchRequest")
            .field("request", &self.request)
            .field("references", &self.references)
            .finish()
    }
}

impl From<ModelRequest> for ModelDispatchRequest {
    fn from(request: ModelRequest) -> Self {
        Self::withholding(request)
    }
}

impl ModelDispatchRequest {
    pub(super) const fn from_parts(
        request: ModelRequest,
        references: ModelDispatchReferences,
    ) -> Self {
        Self {
            request,
            references,
        }
    }

    /// The handle-only request.
    ///
    /// It never contains resolved data and is the value to validate, hash,
    /// clone, log or bind a session to.
    pub const fn request(&self) -> &ModelRequest {
        &self.request
    }

    /// What the request's references resolved to for this dispatch.
    pub const fn references(&self) -> &ModelDispatchReferences {
        &self.references
    }

    /// Splits the value into the handle-only request and its resolutions.
    pub fn into_parts(self) -> (ModelRequest, ModelDispatchReferences) {
        (self.request, self.references)
    }

    /// Discards everything resolved and returns a plain request in which
    /// every entity reference is the unavailable marker.
    ///
    /// Use this in an adapter that cannot keep resolved data inside the one
    /// transport write, for example one that hands the request to another
    /// component. The result holds no reference data.
    pub fn into_unavailable_request(self) -> ModelRequest {
        self.into_unavailable_parts().0
    }

    /// Splits the value into a plain request in which every entity reference
    /// is the unavailable marker, and what the references resolved to.
    ///
    /// The request holds no reference data and may be validated, cloned and
    /// logged. An adapter for a local process uses it for everything except
    /// the one write that delivers the turn, where it passes each marker
    /// block through [`ModelDispatchReferences::wire_json`], which accepts a
    /// marker as well as a handle.
    pub(crate) fn into_unavailable_parts(self) -> (ModelRequest, ModelDispatchReferences) {
        let mut request = self.request;
        let mark = |blocks: &mut [ModelInputBlock]| {
            for block in blocks {
                if let ModelInputBlock::Json { value } = block
                    && let Some(marker) = entity_reference_unavailable_marker(value)
                {
                    *value = marker;
                }
            }
        };
        if let Some(ModelContinuation::StatelessConversation { messages, .. }) =
            &mut request.continuation
        {
            for message in messages {
                if let ModelConversationMessage::User { content } = message {
                    mark(content);
                }
            }
        }
        mark(&mut request.input);
        (request, self.references)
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
    pub(super) fn references_mut(&mut self) -> &mut ModelDispatchReferences {
        &mut self.references
    }
}
