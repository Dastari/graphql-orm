use agql_auth::AuthPrincipal;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationContext, TransactionMode};
use serde::Serialize;

use super::service::OrmAiSkillCatalogService;
use super::support::{map_protection, skill_scope};
use super::types::{MAXIMUM_SKILLS_PER_SCOPE, SkillChecksumContent};
use super::validation::{skill_checksum, validate_instruction_text};
use super::views::{parse_version, skill_view};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_transaction};
use crate::persistence::{
    AiSkillRecord, AiSkillRecordWhereInput, AiSkillVersionRecord, AiSkillVersionRecordWhereInput,
};
use crate::{
    AiError, AiResolvedSkill, AiScope, AiSkillAction, AiSkillView, ProtectedContentEnvelope,
};

impl OrmAiSkillCatalogService {
    pub(super) async fn skills_impl(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiSkillView>, AiError> {
        self.require_access(principal, &scope, AiSkillAction::Read)
            .await?;
        load_scope_skills(&self.database, &scope)
            .await?
            .into_iter()
            .map(|(skill, version)| skill_view(&skill, version.as_ref()))
            .collect()
    }

    pub(super) async fn resolve_enabled_skills_impl(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiResolvedSkill>, AiError> {
        self.require_access(principal, &scope, AiSkillAction::ResolveForRun)
            .await?;
        let policy = self.ready_protection_policy(principal, &scope).await?;
        let rows = load_scope_skills(&self.database, &scope).await?;
        let mut resolved = Vec::new();
        for (skill, version) in rows {
            if !skill.enabled {
                continue;
            }
            let version = version.ok_or_else(|| {
                AiError::InvalidConfiguration(
                    "enabled skill has no current published version".to_owned(),
                )
            })?;
            let parsed = parse_version(&version)?;
            let envelope: ProtectedContentEnvelope =
                serde_json::from_value(version.protected_instructions.clone()).map_err(|_| {
                    AiError::InvalidConfiguration("invalid protected skill instructions".to_owned())
                })?;
            let opened = self
                .content_protector
                .open(
                    &policy,
                    &content_context(
                        "graphql_orm_ai_skill_versions",
                        version.id,
                        "protected_instructions",
                        &scope,
                    ),
                    &envelope,
                )
                .await
                .map_err(map_protection)?;
            let instructions = opened.as_str().map(str::to_owned).ok_or_else(|| {
                AiError::InvalidConfiguration("invalid protected skill instruction type".to_owned())
            })?;
            validate_instruction_text(&instructions).map_err(|_| {
                AiError::InvalidConfiguration("invalid stored skill instructions".to_owned())
            })?;
            let checksum = skill_checksum(SkillChecksumContent {
                version: &version.version,
                instructions: &instructions,
                allowed_tools: &parsed.allowed_tools,
                data_policy: &parsed.data_policy,
                activation_rule: &parsed.activation_rule,
                schemas: &parsed.schemas,
                budgets: &parsed.budgets,
                provenance: &parsed.provenance,
            })?;
            if checksum != version.checksum
                || parsed.provenance.author_subject != version.author_subject
            {
                return Err(AiError::InvalidConfiguration(
                    "skill version checksum or provenance mismatch".to_owned(),
                ));
            }
            resolved.push(AiResolvedSkill {
                skill: skill_view(&skill, Some(&version))?,
                instructions,
                input_schema: parsed.schemas.input,
                output_schema: parsed.schemas.output,
                required_provider_capabilities: to_value(
                    &parsed.data_policy.required_provider_capabilities,
                )?,
            });
        }
        Ok(resolved)
    }
}

async fn load_scope_skills(
    database: &Database<AiOrmBackend>,
    scope: &AiScope,
) -> Result<Vec<(AiSkillRecord, Option<AiSkillVersionRecord>)>, AiError> {
    let scope = scope.clone();
    database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let skills = tx
                    .query::<AiSkillRecord>()
                    .filter(skill_scope_filter(&scope))
                    .default_order()
                    .internal_limit((MAXIMUM_SKILLS_PER_SCOPE + 1) as i64)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                if skills.len() > MAXIMUM_SKILLS_PER_SCOPE
                    || skills.iter().any(|skill| skill_scope(skill) != scope)
                {
                    return Err(OrmPublicError::new(
                        OrmErrorCode::AuthorizationMisconfigured,
                    ));
                }
                let mut rows = Vec::with_capacity(skills.len());
                for skill in skills {
                    let version = load_current_version(tx, &skill).await?;
                    rows.push((skill, version));
                }
                Ok(rows)
            })
        })
        .await
        .map_err(map_transaction)
}

pub(super) async fn load_current_version(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    skill: &AiSkillRecord,
) -> Result<Option<AiSkillVersionRecord>, OrmPublicError> {
    let Some(version_id) = skill.current_version_id else {
        if skill.enabled {
            return Err(OrmPublicError::new(
                OrmErrorCode::AuthorizationMisconfigured,
            ));
        }
        return Ok(None);
    };
    let mut versions = tx
        .query::<AiSkillVersionRecord>()
        .filter(AiSkillVersionRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(version_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if versions.len() != 1 {
        return Err(OrmPublicError::new(
            OrmErrorCode::AuthorizationMisconfigured,
        ));
    }
    let version = versions
        .pop()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured))?;
    if version.skill_id != skill.id || !version.published {
        return Err(OrmPublicError::new(
            OrmErrorCode::AuthorizationMisconfigured,
        ));
    }
    Ok(Some(version))
}

fn skill_scope_filter(scope: &AiScope) -> AiSkillRecordWhereInput {
    AiSkillRecordWhereInput {
        scope_kind: Some(StringFilter {
            eq: Some(scope.kind.clone()),
            ..Default::default()
        }),
        scope_id: Some(StringFilter {
            eq: Some(scope.id.clone()),
            ..Default::default()
        }),
        tenant_id: Some(optional_string_filter(scope.tenant_id.as_deref())),
        ..Default::default()
    }
}

fn optional_string_filter(value: Option<&str>) -> StringFilter {
    match value {
        Some(value) => StringFilter {
            eq: Some(value.to_owned()),
            ..Default::default()
        },
        None => StringFilter {
            is_null: Some(true),
            ..Default::default()
        },
    }
}

fn to_value<T: Serialize>(value: &T) -> Result<serde_json::Value, AiError> {
    serde_json::to_value(value).map_err(|_| AiError::PersistenceFailed)
}
