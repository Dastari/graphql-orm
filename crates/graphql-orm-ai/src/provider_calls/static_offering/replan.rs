//! SDK-minted unstarted static-offering replan context and replacement validation.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::super::plan::AiProviderCallPlan;
use crate::{AiBudgetReservationRequest, AiError, AiRunLease};

/// SDK-minted opportunity to reduce one definitely unstarted native continuation.
///
/// The value has no public constructor or deserializer. It retains the exact original
/// continuation and prepared task context, plus the same shared capability delivery state.
/// The host may reduce only originally offered static definitions and image capacity;
/// provider/model/selection, scope, source, consent, rules and effect evidence stay fixed.
/// At most one callback is admitted after an atomic reservation denial before transport.
#[derive(Clone)]
pub struct AiUnstartedStaticOfferingReplan {
    failed_plan: AiProviderCallPlan,
    delivery: crate::AiCapabilityDeliveryTurn,
    session: crate::AiProviderSessionTurnPlan,
}

impl std::fmt::Debug for AiUnstartedStaticOfferingReplan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AiUnstartedStaticOfferingReplan(<original fenced continuation>)")
    }
}

impl AiUnstartedStaticOfferingReplan {
    /// Reopens the same SDK-owned original continuation and prepared pricing context.
    pub fn continuation(&self) -> crate::AiAgentContinuation {
        self.failed_plan
            .replan_continuation
            .as_ref()
            .expect("private mint requires continuation")
            .as_ref()
            .clone()
    }

    /// Same shared broker/static offering state. All failed-plan freezes must be released.
    pub fn capability_delivery(&self) -> &crate::AiCapabilityDeliveryTurn {
        &self.delivery
    }

    /// Original conservative typed quote. Retain every non-image field exactly; only image
    /// capacity may decrease and the content-bound unstarted idempotency key must change.
    /// This read-only request is pricing evidence, never a reservation or disclosure permit.
    pub fn original_budget_request(&self) -> &AiBudgetReservationRequest {
        &self.failed_plan.budget
    }

    /// Failed finite image quote; the replacement quote must be strictly smaller.
    pub fn image_unit_quote(&self) -> u64 {
        self.failed_plan.budget.estimate.image_units
    }

    pub(crate) fn prepare(
        plan: &AiProviderCallPlan,
        delivery: &crate::AiCapabilityDeliveryTurn,
        session: &crate::AiProviderSessionTurnPlan,
    ) -> Option<Self> {
        if plan.native_reset_evidence.is_none()
            || plan.task_context.is_none()
            || plan.replan_continuation.is_none()
            || plan.capability_offering.is_none()
            || plan.budget.estimate.image_units == 0
            || !delivery.matches_offered_tools(plan.offered_tools())
            || !plan.matches_provider_session_descriptor(session.descriptor())
        {
            return None;
        }
        let mut failed_plan = plan.clone();
        // Retain evidence, never a frozen plan. The coordinator additionally refuses the
        // callback while any external or in-flight clone still owns the shared freeze.
        failed_plan.capability_offering = None;
        Some(Self {
            failed_plan,
            delivery: delivery.clone(),
            session: session.clone(),
        })
    }

    pub(crate) fn ready_for_callback(&self) -> Result<(), AiError> {
        self.delivery.require_unfrozen_static_offering()
    }

    pub(crate) async fn validate_unstarted_cleanup(
        &self,
        lease: &AiRunLease,
        sessions: &dyn crate::AiProviderSessionService,
        now: time::OffsetDateTime,
    ) -> Result<(), AiError> {
        self.ready_for_callback()?;
        self.validate_current_unstarted_cleanup(lease, sessions, now)
            .await
    }

    // After a successful host callback the replacement owns its legitimate new
    // freeze. Recheck the same durable custody, without reapplying the pre-callback
    // requirement that all failed-plan freezes have already been released.
    pub(crate) async fn validate_current_unstarted_cleanup(
        &self,
        lease: &AiRunLease,
        sessions: &dyn crate::AiProviderSessionService,
        now: time::OffsetDateTime,
    ) -> Result<(), AiError> {
        let request = crate::AiProviderStaticOfferingResetRequest {
            evidence: self
                .failed_plan
                .native_reset_evidence
                .clone()
                .ok_or(AiError::Conflict)?,
            planned: self.session.clone(),
            desired_offering_fingerprint: self.failed_plan.offering_fingerprint(),
            definitely_unstarted_budget_denial: true,
        };
        // The error category alone proves neither a deletion nor its cause. Read the exact
        // SDK-marked Deleted tombstone through the dedicated owning authorization path.
        // This performs no rebind or cursor creation and grants the host no deletion proof.
        let seconds = u64::try_from(
            (lease.lease_expires_at() - now)
                .whole_seconds()
                .clamp(1, 30),
        )
        .map_err(|_| AiError::Conflict)?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
        tokio::time::timeout_at(
            deadline,
            sessions.authorize_static_offering_budget_rebind(lease, &request),
        )
        .await
        .map_err(|_| AiError::ProviderFailed)??;
        if tokio::time::Instant::now() >= deadline {
            return Err(AiError::ProviderFailed);
        }
        Ok(())
    }

    pub(crate) fn validate_replacement(
        &self,
        next: &AiProviderCallPlan,
        delivery: &crate::AiCapabilityDeliveryTurn,
        session: &crate::AiProviderSessionTurnPlan,
    ) -> Result<(), AiError> {
        let old = &self.failed_plan;
        let mut original = old.request.clone();
        original.tools.clear();
        let mut replacement = next.request.clone();
        replacement.tools.clear();
        let old_tools = old
            .request
            .tools
            .iter()
            .map(|tool| tool.fingerprint.as_str())
            .collect::<BTreeSet<_>>();
        let new_tools = next
            .request
            .tools
            .iter()
            .map(|tool| tool.fingerprint.as_str())
            .collect::<BTreeSet<_>>();
        let mut next_budget = next.budget.clone();
        next_budget.estimate.image_units = old.budget.estimate.image_units;
        next_budget.idempotency_key = old.budget.idempotency_key.clone();
        let same_transfers = old.transfers.len() == next.transfers.len()
            && old
                .transfers
                .iter()
                .zip(&next.transfers)
                .all(|(old, next)| {
                    if next.estimated_bytes > old.estimated_bytes
                        || next.estimated_tokens > old.estimated_tokens
                    {
                        return false;
                    }
                    let mut normalized = next.clone();
                    normalized.estimated_bytes = old.estimated_bytes;
                    normalized.estimated_tokens = old.estimated_tokens;
                    &normalized == old
                });
        let same_context = old
            .task_context
            .as_ref()
            .zip(next.task_context.as_ref())
            .is_some_and(|(old, next)| Arc::ptr_eq(old, next));
        let same_evidence = old
            .native_reset_evidence
            .as_ref()
            .zip(next.native_reset_evidence.as_ref())
            .is_some_and(|(old, next)| Arc::ptr_eq(old, next));
        if old.provider_kind != next.provider_kind
            || original != replacement
            || old.correlation_id != next.correlation_id
            || !new_tools.is_subset(&old_tools)
            || new_tools == old_tools
            || !self.delivery.shares_run_state(delivery)
            || !delivery.matches_offered_tools(next.offered_tools())
            || session.descriptor() != self.session.descriptor()
            || session.transcript_fingerprint() != self.session.transcript_fingerprint()
            || old.budget.idempotency_key == next.budget.idempotency_key
            || next.budget.estimate.image_units >= old.budget.estimate.image_units
            || next_budget != old.budget
            || !same_transfers
            || !same_context
            || !same_evidence
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }
}
