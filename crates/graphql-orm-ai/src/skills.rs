//! Protected, versioned, non-executable skill and rule contracts.

mod graphql;
mod inputs;
mod schema_bounds;
mod service;
mod views;

pub use graphql::{AiSkillMutationRoot, AiSkillQueryRoot};
pub use inputs::{
    AiSkillActivationInput, AiSkillBudgetInput, AiSkillClassificationInput, AiSkillMaturityInput,
    AiSkillProviderCapabilitiesInput, AiSkillUiIntentBindingInput, PublishAiSkillVersionInput,
    SetAiSkillEnabledInput, UpsertAiSkillInput,
};
pub(crate) use schema_bounds::schema_exceeds_publication_bounds;
#[cfg(test)]
pub(crate) use schema_bounds::{
    MAXIMUM_PUBLISHED_SCHEMA_DEPTH, MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES,
};
pub use service::{AiSkillAccessPolicy, AiSkillAction, AiSkillCatalogService};
pub use views::{AiResolvedSkill, AiSkillUiIntentBindingView, AiSkillVersionView, AiSkillView};
