//! Dispatch-time entity-reference resolution and non-cloneable wire lookup.

use agql_auth::AuthPrincipal;
use serde_json::Value;

#[cfg(doc)]
use super::AiEntityReferenceLimits;
use super::{
    envelopes::{
        anonymous_unavailable_wire_envelope, entity_reference_unavailable_marker,
        envelope_reserved_bytes, envelope_values, is_entity_reference_envelope,
        resolved_wire_envelope, stored_handle, unavailable_wire_envelope, wire_cost,
        withhold_request_entity_references,
    },
    registry::AiEntityReferenceRegistry,
    types::{
        AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES, AiEntityReferenceInput,
        AiEntityReferenceOutcome,
    },
};
use crate::{AiScope, ModelContinuation, ModelConversationMessage, ModelInputBlock, ModelRequest};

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
}

/// A distinct handle of a request: the handle, the bytes reserved for its
/// data, and the bytes its block may occupy on the wire.
type DispatchSlot = (AiEntityReferenceInput, u64, u64);

/// The distinct handles of a handle-only request, oldest first.
fn dispatch_slots(request: &ModelRequest) -> Vec<DispatchSlot> {
    let mut slots: Vec<DispatchSlot> = Vec::new();
    for value in envelope_values(request.continuation.as_ref(), &request.input) {
        let Some(reference) = stored_handle(value) else {
            continue;
        };
        let reserved = envelope_reserved_bytes(value);
        let allowance = serde_json::to_vec(value)
            .ok()
            .and_then(|encoded| u64::try_from(encoded.len()).ok())
            .unwrap_or(0)
            .saturating_add(reserved)
            .saturating_add(AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES);
        match slots.iter_mut().find(|(known, _, _)| *known == reference) {
            Some(slot) => {
                slot.1 = slot.1.min(reserved);
                slot.2 = slot.2.min(allowance);
            }
            None => slots.push((reference, reserved, allowance)),
        }
    }
    slots
}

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
    /// Wraps a request without resolving anything.
    ///
    /// Every entity reference in the request is sent as the unavailable
    /// marker. This is what a dispatch outside the provider-call executor
    /// gets, and what a deployment without a registry gets.
    pub fn withholding(mut request: ModelRequest) -> Self {
        withhold_request_entity_references(&mut request);
        let slots = dispatch_slots(&request);
        let outcomes = slots
            .iter()
            .map(|_| AiEntityReferenceOutcome::Unavailable)
            .collect();
        Self::assemble(request, slots, outcomes, std::time::Instant::now())
    }

    /// Resolves every reference of `request` for `principal`, now.
    ///
    /// The request is first reduced to handles. Each distinct handle, oldest
    /// first across the replayed history and the current input, is then
    /// resolved through the registry hook, at most
    /// [`AiEntityReferenceLimits::maximum_resolutions_per_use`] times. A
    /// reference becomes the unavailable marker when there is no registry,
    /// its kind is not registered, the hook returns nothing or fails, it lies
    /// beyond the cap, or its data does not fit the limits or the bytes its
    /// block reserved in the sealed egress estimate.
    pub(crate) async fn resolve(
        registry: Option<&AiEntityReferenceRegistry>,
        principal: &AuthPrincipal,
        scope: &AiScope,
        mut request: ModelRequest,
    ) -> Self {
        withhold_request_entity_references(&mut request);
        // The freshness of everything resolved below is counted from here,
        // before the first hook call.
        let resolved_at = std::time::Instant::now();
        let slots = dispatch_slots(&request);
        let handles = slots
            .iter()
            .map(|(reference, _, _)| reference.clone())
            .collect::<Vec<_>>();
        let outcomes = match registry {
            Some(registry) if !handles.is_empty() => {
                registry.resolve_outcomes(principal, scope, &handles).await
            }
            _ => handles
                .iter()
                .map(|_| AiEntityReferenceOutcome::Unavailable)
                .collect(),
        };
        Self::assemble(request, slots, outcomes, resolved_at)
    }

    /// Pairs each distinct handle with what is sent for it. A reference that
    /// did not resolve, or whose resolution does not fit what its block
    /// reserved, gets the one unavailable marker, whatever the reason.
    fn assemble(
        request: ModelRequest,
        slots: Vec<DispatchSlot>,
        outcomes: Vec<AiEntityReferenceOutcome>,
        resolved_at: std::time::Instant,
    ) -> Self {
        let mut holds_resolved_data = false;
        let entries = slots
            .into_iter()
            .zip(outcomes)
            .map(|((reference, reserved, allowance), outcome)| {
                let resolved = match outcome {
                    AiEntityReferenceOutcome::Resolved { data } if wire_cost(&data) <= reserved => {
                        Some(resolved_wire_envelope(&reference, data))
                            .filter(|envelope| wire_cost(envelope) <= allowance)
                    }
                    AiEntityReferenceOutcome::Resolved { .. }
                    | AiEntityReferenceOutcome::Unavailable
                    | AiEntityReferenceOutcome::TooLarge => None,
                };
                holds_resolved_data |= resolved.is_some();
                let wire = resolved.unwrap_or_else(|| {
                    Some(unavailable_wire_envelope(&reference))
                        .filter(|marker| wire_cost(marker) <= allowance)
                        .unwrap_or_else(anonymous_unavailable_wire_envelope)
                });
                (reference, wire)
            })
            .collect();
        Self {
            request,
            references: ModelDispatchReferences {
                entries,
                anonymous: anonymous_unavailable_wire_envelope(),
                resolved_at,
                holds_resolved_data,
            },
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
    pub(crate) fn expire_for_test(&mut self) {
        self.references.resolved_at = std::time::Instant::now()
            .checked_sub(
                super::delivery::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE
                    + std::time::Duration::from_secs(1),
            )
            .expect("monotonic clock can step back for expired deadline test");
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
    pub(crate) async fn resolved_for_test(
        mut request: ModelRequest,
        reference: AiEntityReferenceInput,
        data: Value,
    ) -> Self {
        use std::sync::Arc;

        use async_trait::async_trait;

        use super::types::{AiEntityReferenceResolver, AiResolvedEntityReference};
        use crate::AiError;

        struct SingleResolved(AiEntityReferenceInput, Value);

        #[async_trait]
        impl AiEntityReferenceResolver for SingleResolved {
            async fn resolve(
                &self,
                _principal: &AuthPrincipal,
                _scope: &AiScope,
                reference: &AiEntityReferenceInput,
            ) -> Result<Option<AiResolvedEntityReference>, AiError> {
                if reference == &self.0 {
                    Ok(Some(AiResolvedEntityReference::new(self.1.clone())))
                } else {
                    Ok(None)
                }
            }
        }

        let registry = AiEntityReferenceRegistry::new(
            [reference.kind.clone()],
            Arc::new(SingleResolved(reference.clone(), data)),
        )
        .expect("test entity-reference registry should build");
        request.input.push(registry.model_input_block(&reference));
        let principal = AuthPrincipal::from(
            agql_auth::AuthUser::new("reference-test-user".to_owned(), uuid::Uuid::new_v4())
                .with_session(agql_auth::SessionContext::default())
                .with_token_claims(agql_auth::AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    ..agql_auth::AccessTokenMetadata::default()
                }),
        );
        Self::resolve(
            Some(&registry),
            &principal,
            &AiScope::new("project", "test"),
            request,
        )
        .await
    }
}
