use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};

use super::inputs::{PublishAiSkillVersionInput, SetAiSkillEnabledInput, UpsertAiSkillInput};
use super::service::AiSkillCatalogService;
use super::views::AiSkillView;
use crate::{AiError, AiScopeInput};

/// Composable redacted skill query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiSkillQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiSkillQueryRoot {
    /// Lists bounded redacted skill metadata for one exact scope.
    async fn ai_skills(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Vec<AiSkillView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let skills = skill_service(context)?
            .skills(&principal, scope.into())
            .await
            .map_err(extend)?;
        if skills.len() > 100 {
            return Err(AiError::InvalidConfiguration(
                "skill service returned an unbounded list".to_owned(),
            )
            .extend());
        }
        Ok(skills)
    }
}

/// Composable skill-management mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiSkillMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiSkillMutationRoot {
    /// Creates or CAS-updates safe logical skill metadata.
    async fn upsert_ai_skill(
        &self,
        context: &Context<'_>,
        input: UpsertAiSkillInput,
    ) -> async_graphql::Result<AiSkillView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        skill_service(context)?
            .upsert_skill(&principal, input)
            .await
            .map_err(extend)
    }

    /// Publishes one protected immutable skill version.
    async fn publish_ai_skill_version(
        &self,
        context: &Context<'_>,
        input: PublishAiSkillVersionInput,
    ) -> async_graphql::Result<AiSkillView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        skill_service(context)?
            .publish_version(&principal, input)
            .await
            .map_err(extend)
    }

    /// Enables or disables the current published version.
    async fn set_ai_skill_enabled(
        &self,
        context: &Context<'_>,
        input: SetAiSkillEnabledInput,
    ) -> async_graphql::Result<AiSkillView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        skill_service(context)?
            .set_enabled(&principal, input)
            .await
            .map_err(extend)
    }
}

fn skill_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiSkillCatalogService>> {
    context
        .data_opt::<Arc<dyn AiSkillCatalogService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI skill catalog service is missing".to_owned()).extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
