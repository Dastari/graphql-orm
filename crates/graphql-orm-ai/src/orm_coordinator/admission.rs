//! Durable-wait admission and checkpoint-adoption failure codes.

use crate::{AiAgentLoopGuard, AiError, AiProviderCallPlan};

/// Applies a final durable-wait admission to the planned provider turn.
///
/// A refused result the turn would deliver now fails it with the refusal's
/// code (`capability_stale` or `subscription_authority_revoked`). A refused
/// result in stateless replay history is replaced with the fixed withheld
/// marker, and the loop guard is rebound to the changed history. A failed
/// admission fails the turn closed.
pub(crate) fn apply_subscription_admission(
    admission: Result<Vec<crate::AiWithheldSubscriptionResult>, AiError>,
    provider_plan: &mut AiProviderCallPlan,
    guard: &mut AiAgentLoopGuard,
) -> Result<(), &'static str> {
    const FAILED: &str = crate::AiSubscriptionAdmissionFailure::Unapplied.code();
    let withheld = admission.map_err(|_| FAILED)?;
    let before = provider_plan.continuation_chain_reference();
    match provider_plan.withhold_subscription_results(&withheld) {
        Ok(false) => Ok(()),
        Ok(true) => guard
            .rebind_withheld_history(
                before.as_deref(),
                provider_plan.continuation_chain_reference(),
            )
            .map_err(|_| FAILED),
        Err(failure) => Err(failure.code()),
    }
}

/// Durable recovery code of a failed checkpoint adoption.
///
/// An adoption the adopter refused because the capability it resumes was
/// removed or replaced ([`crate::AI_CAPABILITY_STALE`]) records
/// `capability_stale`, so operator alerts keyed on that reason fire for a
/// resumption exactly as for a claim. Every other failure keeps `fallback`.
pub(crate) fn adoption_failure_code<T>(
    adopted: &Result<T, AiError>,
    fallback: &'static str,
) -> &'static str {
    match adopted {
        Err(AiError::InvalidInput(message)) if message == crate::AI_CAPABILITY_STALE => {
            "capability_stale"
        }
        _ => fallback,
    }
}
