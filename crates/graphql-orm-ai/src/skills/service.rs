use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use super::inputs::{PublishAiSkillVersionInput, SetAiSkillEnabledInput, UpsertAiSkillInput};
use super::views::{AiResolvedSkill, AiSkillView};
use crate::{AiError, AiScope};

/// Administrative or runtime skill-catalog action evaluated by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiSkillAction {
    /// Read redacted skill/version metadata.
    Read,
    /// Create or rename a logical skill, or audit its legacy schema history.
    ManageSkill,
    /// Publish an immutable protected instruction version.
    PublishVersion,
    /// Enable or disable selection of the current published version.
    SetEnabled,
    /// Resolve protected instructions for a freshly authorized run.
    ResolveForRun,
}

/// Host-owned authorization for the exact skill action and scope.
#[async_trait]
pub trait AiSkillAccessPolicy: Send + Sync {
    /// Returns whether the current principal may perform the action. A skill
    /// policy decision never grants any tool, resolver, egress, or budget
    /// capability described by that skill.
    async fn can_access_skill(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiSkillAction,
    ) -> bool;
}

/// Authenticated, GraphQL-managed skill catalog.
#[async_trait]
pub trait AiSkillCatalogService: Send + Sync {
    /// Lists at most 100 redacted skills in one exact scope.
    async fn skills(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiSkillView>, AiError>;

    /// Creates or CAS-updates safe logical metadata.
    async fn upsert_skill(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiSkillInput,
    ) -> Result<AiSkillView, AiError>;

    /// Publishes an immutable protected version and makes it current.
    async fn publish_version(
        &self,
        principal: &AuthPrincipal,
        input: PublishAiSkillVersionInput,
    ) -> Result<AiSkillView, AiError>;

    /// Enables or disables selection of the current published version.
    async fn set_enabled(
        &self,
        principal: &AuthPrincipal,
        input: SetAiSkillEnabledInput,
    ) -> Result<AiSkillView, AiError>;

    /// Resolves enabled exact-scope versions for a current, freshly
    /// rehydrated principal. Callers must independently revalidate every
    /// requested capability before use.
    async fn resolve_enabled_skills(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiResolvedSkill>, AiError>;
}
