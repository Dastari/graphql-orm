//! Security-ordered execution of one provider call for a fenced run.

mod dispatch;
mod dynamic_tools;
mod egress;
mod executor;
mod limits;
mod plan;
mod plan_tools;
mod result;
mod retained_turn;
mod static_offering;
mod tool_media;
mod tool_source_delivery;
mod usage;
mod withheld_replay;

#[path = "provider_maintenance.rs"]
pub(crate) mod maintenance;

#[cfg(test)]
#[cfg_attr(not(feature = "sqlite"), allow(dead_code, unused_imports))]
mod tests;

pub use dynamic_tools::{AiProviderDynamicToolExecution, AiProviderDynamicToolOutcome};
pub use executor::AiProviderCallExecutor;
pub use limits::{
    AiProviderAttachmentResolutionLimits, AiProviderCallLimits, AiProviderEgressRequirement,
};
pub use plan::AiProviderCallPlan;
pub use result::{AiProviderCallResult, AiProviderToolCall};
pub use static_offering::AiUnstartedStaticOfferingReplan;
pub use usage::{AiProviderBuiltinUsage, AiProviderUsageAccounting, AiProviderUsageObservation};
pub use withheld_replay::AiSubscriptionAdmissionFailure;

pub(crate) use tool_source_delivery::ToolSourceDelivery;
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use withheld_replay::withheld_subscription_output;
pub(crate) use withheld_replay::{
    ReplayToolSource, replay_tool_source, valid_withheld_replay_output, withheld_replay_manifest,
};
