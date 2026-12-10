//! Skill creation and compare-and-swap metadata upsert mutation.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::resolution::load_current_version;
use super::super::service::OrmAiSkillCatalogService;
use super::super::support::skill_scope;
use super::super::validation::validate_safe_text;
use super::super::views::skill_view;
use super::helpers::insert_skill_audit;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSkillRecord, AiSkillRecordWhereInput, CreateAiSkillRecordInput, UpdateAiSkillRecordInput,
};
use crate::{AiError, AiScope, AiSkillAction, AiSkillView, UpsertAiSkillInput};

impl OrmAiSkillCatalogService {
    pub(in super::super) async fn upsert_skill_impl(
        &self,
        principal: &AuthPrincipal,
        input: UpsertAiSkillInput,
    ) -> Result<AiSkillView, AiError> {
        self.require_recent_mfa(principal)?;
        let scope: AiScope = input.scope.into();
        self.require_access(principal, &scope, AiSkillAction::ManageSkill)
            .await?;
        let name = input.name.trim().to_owned();
        let description = input.description.trim().to_owned();
        validate_safe_text(&name, 200, false, "skill name")?;
        validate_safe_text(&description, 4_000, true, "skill description")?;
        if input.id.is_some() != input.expected_version.is_some()
            || input.expected_version.is_some_and(|version| version < 0)
        {
            return Err(AiError::InvalidInput(
                "invalid skill CAS identity".to_owned(),
            ));
        }
        let actor = principal.subject().to_owned();
        let skill_id = input.id;
        let expected_version = input.expected_version;
        let scope_for_tx = scope.clone();
        let (skill, version) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let skill = match (skill_id, expected_version) {
                        (None, None) => tx
                            .insert::<AiSkillRecord>(CreateAiSkillRecordInput {
                                scope_kind: scope_for_tx.kind.clone(),
                                scope_id: scope_for_tx.id.clone(),
                                tenant_id: scope_for_tx.tenant_id.clone(),
                                name,
                                description,
                                enabled: false,
                                current_version_id: None,
                                created_by_subject: actor.clone(),
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                        (Some(id), Some(expected)) => {
                            let current = tx
                                .find_by_id::<AiSkillRecord>(&id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            if skill_scope(&current) != scope_for_tx {
                                return Err(OrmPublicError::not_found());
                            }
                            match tx
                                .compare_and_swap::<AiSkillRecord>(
                                    &id,
                                    expected,
                                    AiSkillRecordWhereInput::default(),
                                    UpdateAiSkillRecordInput {
                                        name: Some(name),
                                        description: Some(description),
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
                            }
                        }
                        _ => return Err(OrmPublicError::new(OrmErrorCode::InvalidInput)),
                    };
                    insert_skill_audit(
                        tx,
                        &actor,
                        "ai.skill.upsert",
                        skill.id,
                        "skill_metadata_updated",
                    )
                    .await?;
                    let version = load_current_version(tx, &skill).await?;
                    Ok((skill, version))
                })
            })
            .await
            .map_err(map_transaction)?;
        skill_view(&skill, version.as_ref())
    }
}
