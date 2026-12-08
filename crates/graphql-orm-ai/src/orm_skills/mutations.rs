use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use serde::Serialize;
use uuid::Uuid;

use super::resolution::load_current_version;
use super::service::OrmAiSkillCatalogService;
use super::support::{map_protection, skill_scope};
use super::types::{
    MAXIMUM_VERSIONS_BEFORE_PUBLICATION, PreparedSkillVersion, SKILL_POLICY_FORMAT_VERSION,
    SkillChecksumContent, StoredActivationRule, StoredAllowedTools, StoredBudgets,
    StoredDataPolicy, StoredProvenance, StoredProviderCapabilities, StoredSchemas,
};
use super::validation::{
    normalized_fingerprints, normalized_logical_types, normalized_ui_intent_bindings,
    skill_checksum, validate_budget, validate_instruction_text, validate_published_schema,
    validate_safe_text, validate_version_label,
};
use super::views::skill_view;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_transaction};
use crate::persistence::{
    AiAuditEventRecord, AiSkillRecord, AiSkillRecordWhereInput, AiSkillVersionRecord,
    AiSkillVersionRecordWhereInput, CreateAiAuditEventRecordInput, CreateAiSkillRecordInput,
    CreateAiSkillVersionRecordInput, UpdateAiSkillRecordInput,
};
use crate::{
    AiError, AiScope, AiSkillAction, AiSkillView, PublishAiSkillVersionInput,
    SetAiSkillEnabledInput, UpsertAiSkillInput,
};

impl OrmAiSkillCatalogService {
    async fn prepare_version(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        input: PublishAiSkillVersionInput,
    ) -> Result<PreparedSkillVersion, AiError> {
        validate_version_label(&input.version)?;
        validate_instruction_text(&input.instructions)?;
        let allowed_tools = normalized_fingerprints(input.allowed_tool_fingerprints)?;
        let allowed_proposal_types =
            normalized_logical_types(input.allowed_proposal_types, "proposal type")?;
        let allowed_ui_intents = normalized_ui_intent_bindings(input.allowed_ui_intents)?;
        validate_published_schema(&input.input_schema.0, "skill input")?;
        validate_published_schema(&input.output_schema.0, "skill output")?;
        validate_budget(
            input.budget.maximum_steps,
            input.budget.maximum_duration_seconds,
            input.budget.maximum_output_tokens,
            input.budget.maximum_cost_microunits,
        )?;

        let id = Uuid::new_v4();
        let policy = self.ready_protection_policy(principal, scope).await?;
        let envelope = self
            .content_protector
            .protect(
                &policy,
                &content_context(
                    "graphql_orm_ai_skill_versions",
                    id,
                    "protected_instructions",
                    scope,
                ),
                serde_json::Value::String(input.instructions.clone()),
            )
            .await
            .map_err(map_protection)?;
        let protected_instructions =
            serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)?;
        let allowed_tools = StoredAllowedTools {
            version: SKILL_POLICY_FORMAT_VERSION,
            fingerprints: allowed_tools,
        };
        let data_policy = StoredDataPolicy {
            version: SKILL_POLICY_FORMAT_VERSION,
            maximum_classification: input.maximum_classification.as_str().to_owned(),
            maximum_tool_maturity: input.maximum_tool_maturity.as_str().to_owned(),
            required_provider_capabilities: StoredProviderCapabilities {
                image_input: input.required_provider_capabilities.image_input,
                file_input: input.required_provider_capabilities.file_input,
                structured_output: input.required_provider_capabilities.structured_output,
                custom_tools: input.required_provider_capabilities.custom_tools,
                web_search: input.required_provider_capabilities.web_search,
                image_generation: input.required_provider_capabilities.image_generation,
            },
            allowed_proposal_types,
            allowed_ui_intents,
        };
        let activation_rule = StoredActivationRule {
            version: SKILL_POLICY_FORMAT_VERSION,
            kind: input.activation.as_str().to_owned(),
        };
        let schemas = StoredSchemas {
            version: SKILL_POLICY_FORMAT_VERSION,
            input: input.input_schema.0,
            output: input.output_schema.0,
        };
        let budgets = StoredBudgets {
            version: SKILL_POLICY_FORMAT_VERSION,
            maximum_steps: input.budget.maximum_steps,
            maximum_duration_seconds: input.budget.maximum_duration_seconds,
            maximum_output_tokens: input.budget.maximum_output_tokens,
            maximum_cost_microunits: input.budget.maximum_cost_microunits,
        };
        let provenance = StoredProvenance {
            version: SKILL_POLICY_FORMAT_VERSION,
            source: "authenticated_graphql".to_owned(),
            author_subject: principal.subject().to_owned(),
        };
        let checksum = skill_checksum(SkillChecksumContent {
            version: &input.version,
            instructions: &input.instructions,
            allowed_tools: &allowed_tools,
            data_policy: &data_policy,
            activation_rule: &activation_rule,
            schemas: &schemas,
            budgets: &budgets,
            provenance: &provenance,
        })?;
        Ok(PreparedSkillVersion {
            id,
            version: input.version,
            protected_instructions,
            allowed_tools,
            data_policy,
            activation_rule,
            schemas,
            budgets,
            provenance,
            checksum,
            enable: input.enable,
        })
    }

    pub(super) async fn upsert_skill_impl(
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

    pub(super) async fn publish_version_impl(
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

    pub(super) async fn set_enabled_impl(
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

async fn insert_skill_audit(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    actor: &str,
    action: &str,
    skill_id: Uuid,
    reason_code: &str,
) -> Result<(), OrmPublicError> {
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "user".to_owned(),
        actor_subject: actor.to_owned(),
        action: action.to_owned(),
        resource_kind: "ai_skill".to_owned(),
        resource_reference: skill_id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id: Uuid::new_v4().to_string(),
        causation_id: None,
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

fn to_json<T: Serialize>(value: &T) -> Result<serde_json::Value, OrmPublicError> {
    serde_json::to_value(value).map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

fn hide_inaccessible_id(error: AiError) -> AiError {
    match error {
        AiError::Forbidden => AiError::NotFound,
        other => other,
    }
}
