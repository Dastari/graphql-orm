//! Immutable skill-version publication mutation.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiSkillCatalogService;
use super::super::support::skill_scope;
use super::super::types::MAXIMUM_VERSIONS_BEFORE_PUBLICATION;
use super::super::views::skill_view;
use super::helpers::{hide_inaccessible_id, insert_skill_audit, to_json};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSkillRecord, AiSkillRecordWhereInput, AiSkillVersionRecord, AiSkillVersionRecordWhereInput,
    CreateAiSkillVersionRecordInput, UpdateAiSkillRecordInput,
};
use crate::{AiError, AiSkillAction, AiSkillView, PublishAiSkillVersionInput};

impl OrmAiSkillCatalogService {
    pub(in super::super) async fn publish_version_impl(
        &self,
        principal: &AuthPrincipal,
        input: PublishAiSkillVersionInput,
    ) -> Result<AiSkillView, AiError> {
        self.require_recent_mfa(principal)?;
        if input.expected_skill_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid skill CAS version".to_owned(),
            ));
        }
        let skill = self.load_skill(input.skill_id).await?;
        let scope = skill_scope(&skill);
        self.require_access(principal, &scope, AiSkillAction::PublishVersion)
            .await
            .map_err(hide_inaccessible_id)?;
        let expected_skill_version = input.expected_skill_version;
        let skill_id = input.skill_id;
        let prepared = self.prepare_version(principal, &scope, input).await?;
        let actor = principal.subject().to_owned();
        let (skill, version) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiSkillRecord>(&skill_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.row_version != expected_skill_version
                        || skill_scope(&current) != scope
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let duplicate = tx
                        .query::<AiSkillVersionRecord>()
                        .filter(AiSkillVersionRecordWhereInput {
                            skill_id: Some(UuidFilter {
                                eq: Some(skill_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(MAXIMUM_VERSIONS_BEFORE_PUBLICATION + 1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if duplicate.len() as i64 > MAXIMUM_VERSIONS_BEFORE_PUBLICATION {
                        return Err(OrmPublicError::new(
                            OrmErrorCode::AuthorizationMisconfigured,
                        ));
                    }
                    if duplicate
                        .iter()
                        .any(|version| version.version == prepared.version)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let version = tx
                        .insert::<AiSkillVersionRecord>(CreateAiSkillVersionRecordInput {
                            id: prepared.id,
                            skill_id,
                            version: prepared.version,
                            protected_instructions: prepared.protected_instructions,
                            allowed_tools: to_json(&prepared.allowed_tools)?,
                            data_policy: to_json(&prepared.data_policy)?,
                            activation_rule: to_json(&prepared.activation_rule)?,
                            schemas: to_json(&prepared.schemas)?,
                            budgets: to_json(&prepared.budgets)?,
                            provenance: to_json(&prepared.provenance)?,
                            checksum: prepared.checksum,
                            published: true,
                            author_subject: actor.clone(),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated = match tx
                        .compare_and_swap::<AiSkillRecord>(
                            &skill_id,
                            expected_skill_version,
                            AiSkillRecordWhereInput::default(),
                            UpdateAiSkillRecordInput {
                                current_version_id: Some(Some(version.id)),
                                enabled: Some(prepared.enable),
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
                        "ai.skill_version.publish",
                        skill_id,
                        "immutable_version_published",
                    )
                    .await?;
                    Ok((updated, version))
                })
            })
            .await
            .map_err(map_transaction)?;
        skill_view(&skill, Some(&version))
    }
}
