//! Capability delivery mode selection, initial surface preparation, and offering plan freeze guards.

mod definitions;
mod planning;
mod prepare;
mod types;

pub use definitions::capability_broker_definitions;
pub(super) use definitions::{discovery_definition, fixed_broker_definitions};
pub use planning::{plan_capability_delivery, select_capability_delivery_mode};
pub use prepare::{prepare_capability_delivery_surface, prepare_client_deferred_continuation};
pub use types::AiCapabilityDeliverySurface;
pub(crate) use types::AiCapabilityOfferingPlanGuard;
pub(super) use types::{AiCapabilityOfferingSnapshot, AiCapabilityOfferingState};
