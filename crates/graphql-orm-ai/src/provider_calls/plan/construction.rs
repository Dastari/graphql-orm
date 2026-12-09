//! Construction, static proof binding, and task-context budget admission for [`AiProviderCallPlan`].

use std::collections::BTreeSet;

use super::super::limits::MAXIMUM_PROVIDER_TRANSFERS;
use super::AiProviderCallPlan;
use crate::{
    AiBudgetReservationRequest, AiEgressCapability, AiEgressManifest, AiError, ModelRequest,
    ProviderKind,
};

/// Input-token admission of one prepared task-context continuation.
///
/// Returns `Ok(false)` when the reservation covers the whole sealed figure, and `Ok(true)` when
/// a provider-retained continuation's reservation covers only the per-turn share (the whole
/// figure minus the tool surface frozen at registration). The caller must then redeem the
/// admission only through a provider session that proves the frozen surface.
pub(in crate::provider_calls) fn task_context_budget_admission(
    reserved_input_tokens: u64,
    whole_tokens: u64,
    tool_surface_tokens: u64,
    provider_retained_continuation: bool,
) -> Result<bool, AiError> {
    if reserved_input_tokens >= whole_tokens {
        return Ok(false);
    }
    if provider_retained_continuation
        && reserved_input_tokens >= whole_tokens.saturating_sub(tool_surface_tokens)
    {
        return Ok(true);
    }
    Err(AiError::PreTransportBudgetDenied)
}

impl AiProviderCallPlan {
    /// Creates and statically binds a provider call to its budget and egress
    /// manifests.
    ///
    /// Exactly one model-inference manifest is required. Attachment and
    /// provider-built-in capabilities require their own additional manifests.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed request/correlation,
    /// custom tools, mismatched provider/model/session/run/scope, duplicate or
    /// absent model-inference manifest, duplicate manifest, or more than 288
    /// transfers. The larger bound accommodates an exact proof for each item
    /// in one bounded stateless tool-result replay.
    pub fn new(
        provider_kind: ProviderKind,
        request: ModelRequest,
        budget: AiBudgetReservationRequest,
        transfers: Vec<AiEgressManifest>,
        correlation_id: impl Into<String>,
    ) -> Result<Self, AiError> {
        Self::new_internal(
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id.into(),
            false,
        )
    }

    pub(in crate::provider_calls) fn new_internal(
        provider_kind: ProviderKind,
        mut request: ModelRequest,
        budget: AiBudgetReservationRequest,
        mut transfers: Vec<AiEgressManifest>,
        correlation_id: String,
        allow_bound_tools: bool,
    ) -> Result<Self, AiError> {
        // A plan is cloned, retried and stored, so it holds entity-reference
        // handles only, whatever the caller supplied. The byte estimate
        // sealed below reserves room for what each handle may resolve to at
        // dispatch.
        crate::withhold_request_entity_references(&mut request);
        request
            .validate()
            .map_err(|_| AiError::InvalidInput("invalid provider call plan".to_owned()))?;
        if (!allow_bound_tools && !request.tools.is_empty())
            || correlation_id.trim().is_empty()
            || correlation_id.len() > 512
            || transfers.is_empty()
            || transfers.len() > MAXIMUM_PROVIDER_TRANSFERS
            || budget.provider_kind != provider_kind
            || budget.model != request.model
            || budget.reasoning_effort != request.reasoning_effort
        {
            return Err(AiError::InvalidInput(
                "invalid provider call plan".to_owned(),
            ));
        }
        let final_bytes = request
            .conservative_provider_egress_bytes(&provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let final_tokens = request
            .conservative_provider_egress_tokens(&provider_kind)
            .map_err(|_| AiError::InvalidInput("invalid provider call projection".to_owned()))?;
        let inference = transfers
            .iter_mut()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .ok_or_else(|| {
                AiError::InvalidInput("provider plan has no inference manifest".to_owned())
            })?;
        inference.estimated_bytes = final_bytes;
        inference.estimated_tokens = final_tokens;
        let mut manifest_hashes = BTreeSet::new();
        if transfers.iter().any(|manifest| {
            manifest.provider_kind != provider_kind.as_str()
                || manifest.model != request.model
                || manifest.session_id != Some(budget.session_id)
                || manifest.run_id != Some(budget.run_id)
                || manifest.scope != budget.scope
                || !manifest_hashes.insert(manifest.stable_hash())
        }) || transfers
            .iter()
            .filter(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .count()
            != 1
        {
            return Err(AiError::InvalidInput(
                "provider plan proofs are not exactly bound".to_owned(),
            ));
        }
        transfers.sort_by_key(|manifest| {
            usize::from(manifest.capability != AiEgressCapability::ModelInference)
        });
        Ok(Self {
            provider_kind,
            request,
            budget,
            transfers,
            correlation_id,
            tool_rule_bindings: Vec::new(),
            classified_native: false,
            capability_offering: None,
            native_reset_evidence: None,
            frozen_tool_surface_admission: false,
            task_context: None,
            replan_continuation: None,
            task_context_only: false,
            static_offering_reset_receipt: None,
        })
    }
}
