//! Capability delivery surface types, offering snapshots, and plan freeze guards.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use crate::{AiError, ModelToolDefinition};

#[cfg(doc)]
use super::super::AiCapabilityDeliveryTurn;
use super::super::limits::AiCapabilityDeliveryMode;

/// Exact initial tool surface produced for one coordinator-selected mode.
#[derive(Clone, Debug)]
pub struct AiCapabilityDeliverySurface {
    pub(in crate::capability_delivery) mode: AiCapabilityDeliveryMode,
    pub(in crate::capability_delivery) tools: Vec<ModelToolDefinition>,
    pub(in crate::capability_delivery) offering: Option<AiCapabilityOfferingSnapshot>,
}

#[derive(Debug)]
pub(in crate::capability_delivery) struct AiCapabilityOfferingState {
    pub(in crate::capability_delivery) tools: Vec<ModelToolDefinition>,
    pub(in crate::capability_delivery) static_fingerprints: BTreeSet<String>,
    pub(in crate::capability_delivery) generation: u64,
    pub(in crate::capability_delivery) frozen_plans: usize,
}

#[derive(Clone, Debug)]
pub(in crate::capability_delivery) struct AiCapabilityOfferingSnapshot {
    pub(in crate::capability_delivery) state: Arc<Mutex<AiCapabilityOfferingState>>,
    pub(in crate::capability_delivery) generation: u64,
}

impl PartialEq for AiCapabilityDeliverySurface {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode && self.tools == other.tools
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AiCapabilityOfferingPlanGuard(Arc<AiCapabilityOfferingPlanFreeze>);

#[derive(Debug)]
struct AiCapabilityOfferingPlanFreeze {
    state: Arc<Mutex<AiCapabilityOfferingState>>,
    generation: u64,
}

impl Drop for AiCapabilityOfferingPlanFreeze {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.frozen_plans = state.frozen_plans.saturating_sub(1);
    }
}

impl AiCapabilityOfferingPlanGuard {
    pub(crate) fn validate(&self) -> Result<(), AiError> {
        let state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.generation != self.0.generation {
            return Err(AiError::Conflict);
        }
        Ok(())
    }
}

impl AiCapabilityDeliverySurface {
    /// Selected mode.
    pub const fn mode(&self) -> AiCapabilityDeliveryMode {
        self.mode
    }

    /// Exact initial provider definitions. Client-deferred mode contains only
    /// discovery; provider-deferred mode contains filtered definitions marked
    /// for native deferred loading. A run-owned surface returned by
    /// [`AiCapabilityDeliveryTurn::current_surface`] also retains the exact
    /// static bootstrap definitions fingerprinted into its session binding.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    pub(crate) fn freeze_offering(&self) -> Result<Option<AiCapabilityOfferingPlanGuard>, AiError> {
        let Some(snapshot) = &self.offering else {
            return Ok(None);
        };
        let mut state = snapshot
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.generation != snapshot.generation || state.tools != self.tools {
            return Err(AiError::Conflict);
        }
        state.frozen_plans = state.frozen_plans.checked_add(1).ok_or(AiError::Conflict)?;
        Ok(Some(AiCapabilityOfferingPlanGuard(Arc::new(
            AiCapabilityOfferingPlanFreeze {
                state: snapshot.state.clone(),
                generation: snapshot.generation,
            },
        ))))
    }
}
