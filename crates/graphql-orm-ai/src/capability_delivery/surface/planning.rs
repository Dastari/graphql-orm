//! Capability delivery mode selection and single-step turn planning.

use crate::{AiError, ModelToolDefinition, ProviderCapabilities};

use super::super::limits::{
    AiCapabilityDeliveryDecision, AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode,
    capability_definition_bytes,
};
use super::prepare::prepare_capability_delivery_surface;
use super::types::AiCapabilityDeliverySurface;

/// Selects the safest admissible delivery mode from provider declarations and
/// exact definition size. Prompt text cannot influence this decision.
///
/// Above the eager limits a provider that supports both `ProviderDeferred`
/// and `FixedBroker` gets the constant-size fixed broker by default, so no
/// selected mode's request size grows with the catalogue. Clear
/// [`AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces`] to
/// keep native deferred loading. The selected mode is part of the retained
/// session binding, so changing it rebinds retained sessions.
///
/// # Errors
///
/// Returns a configuration error when no provider-declared mode can represent
/// the requested surface.
pub fn select_capability_delivery_mode(
    provider: &ProviderCapabilities,
    exact_definition_count: usize,
    exact_definition_bytes: usize,
    retained_definitions_frozen: bool,
    limits: AiCapabilityDeliveryLimits,
) -> Result<AiCapabilityDeliveryDecision, AiError> {
    limits.validate()?;
    let supported = &provider.capability_delivery_modes;
    let eager_fits = exact_definition_count <= usize::from(limits.maximum_eager_definitions)
        && exact_definition_bytes <= limits.maximum_eager_definition_bytes as usize;
    let selected = if retained_definitions_frozen
        && supported.contains(&AiCapabilityDeliveryMode::FixedBroker)
    {
        Some(AiCapabilityDeliveryMode::FixedBroker)
    } else if eager_fits && supported.contains(&AiCapabilityDeliveryMode::EagerExact) {
        Some(AiCapabilityDeliveryMode::EagerExact)
    } else if supported.contains(&AiCapabilityDeliveryMode::ProviderDeferred) {
        if limits.prefer_fixed_broker_for_large_surfaces
            && !eager_fits
            && supported.contains(&AiCapabilityDeliveryMode::FixedBroker)
        {
            // Never choose a mode whose request size grows with the
            // catalogue while a constant-size one is available.
            Some(AiCapabilityDeliveryMode::FixedBroker)
        } else {
            Some(AiCapabilityDeliveryMode::ProviderDeferred)
        }
    } else if !retained_definitions_frozen
        && supported.contains(&AiCapabilityDeliveryMode::ClientDeferred)
    {
        Some(AiCapabilityDeliveryMode::ClientDeferred)
    } else if supported.contains(&AiCapabilityDeliveryMode::FixedBroker) {
        Some(AiCapabilityDeliveryMode::FixedBroker)
    } else {
        None
    };
    selected
        .map(|mode| AiCapabilityDeliveryDecision { mode })
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "provider has no admissible capability delivery mode".to_owned(),
            )
        })
}

/// Selects the delivery mode and builds the exact initial surface in one step.
///
/// This is the single per-turn entry point: it measures the already-filtered
/// exact definitions, calls [`select_capability_delivery_mode`], then
/// [`prepare_capability_delivery_surface`]. Prompt text never reaches either
/// decision.
///
/// # Errors
///
/// Returns a safe error when no provider-declared mode can represent the
/// surface, the limits are invalid, or a definition is malformed.
pub fn plan_capability_delivery(
    provider: &ProviderCapabilities,
    index_fingerprint: &str,
    filtered_exact_definitions: Vec<ModelToolDefinition>,
    retained_definitions_frozen: bool,
    limits: AiCapabilityDeliveryLimits,
) -> Result<AiCapabilityDeliverySurface, AiError> {
    let bytes = capability_definition_bytes(&filtered_exact_definitions)?;
    let decision = select_capability_delivery_mode(
        provider,
        filtered_exact_definitions.len(),
        bytes,
        retained_definitions_frozen,
        limits,
    )?;
    prepare_capability_delivery_surface(decision, index_fingerprint, filtered_exact_definitions)
}
