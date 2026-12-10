use agql_auth::AuthPrincipal;

use crate::{AiScope, ModelRequest};

use super::super::AiEntityReferenceOutcome;
use super::super::envelopes::{
    anonymous_unavailable_wire_envelope, envelope_reserved_bytes, envelope_values,
    resolved_wire_envelope, unavailable_wire_envelope, withhold_request_entity_references,
};
use super::super::handles::stored_handle;
use super::super::registry::{AiEntityReferenceRegistry, wire_cost};
use super::super::types::{AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES, AiEntityReferenceInput};
use super::references::ModelDispatchReferences;
use super::request::ModelDispatchRequest;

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
    /// [`AiEntityReferenceLimits::maximum_resolutions_per_use`](super::super::AiEntityReferenceLimits::maximum_resolutions_per_use)
    /// times. A reference becomes the unavailable marker when there is no
    /// registry, its kind is not registered, the hook returns nothing or
    /// fails, it lies beyond the cap, or its data does not fit the limits or
    /// the bytes its block reserved in the sealed egress estimate.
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
        Self::from_parts(
            request,
            ModelDispatchReferences::new(entries, resolved_at, holds_resolved_data),
        )
    }
}
