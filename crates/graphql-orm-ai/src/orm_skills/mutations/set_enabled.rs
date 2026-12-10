//! Skill enable/disable toggle mutation.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::resolution::load_current_version;
use super::super::service::OrmAiSkillCatalogService;
use super::super::support::skill_scope;
use super::super::views::skill_view;
use super::helpers::{hide_inaccessible_id, insert_skill_audit};
use crate::orm_support::map_transaction;
use crate::persistence::{AiSkillRecord, AiSkillRecordWhereInput, UpdateAiSkillRecordInput};
use crate::{AiError, AiSkillAction, AiSkillView, SetAiSkillEnabledInput};

impl OrmAiSkillCatalogService {
    pub(in super::super) async fn set_enabled_impl(
        &self,
        principal: &AuthPrincipal,
        input: SetAiSkillEnabledInput,
    ) -> Result<AiSkillView, AiError> {
        self.require_recent_mfa(principal)?;
        if input.expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid skill CAS version".to_owned(),
            ));
        }
        let existing = self.load_skill(input.skill_id).await?;
        let scope = skill_scope(&existing);
        self.require_access(principal, &scope, AiSkillAction::SetEnabled)
            .await
            .map_err(hide_inaccessible_id)?;
        let actor = principal.subject().to_owned();
        let (skill, version) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiSkillRecord>(&input.skill_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if skill_scope(&current) != scope {
                        return Err(OrmPublicError::not_found());
                    }
                    let version = load_current_version(tx, &current).await?;
                    if input.enabled && version.is_none() {
                        return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
                    }
                    let updated = match tx
                        .compare_and_swap::<AiSkillRecord>(
                            &input.skill_id,
                            input.expected_version,
                            AiSkillRecordWhereInput::default(),
                            UpdateAiSkillRecordInput {
                                enabled: Some(input.enabled),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                    {
                        ConditionalUpdateOutcome::Updated(skill) => skill,
                        ConditionalUpdateOutcome::NotFound => {
                            return Err(OrmPublicError::not_found());
                        }
                        ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    insert_skill_audit(
                        tx,
                        &actor,
                        "ai.skill.set_enabled",
                        updated.id,
                        if input.enabled {
                            "skill_enabled"
                        } else {
                            "skill_disabled"
                        },
                    )
                    .await?;
                    Ok((updated, version))
                })
            })
            .await
            .map_err(map_transaction)?;
        skill_view(&skill, version.as_ref())
    }
}
