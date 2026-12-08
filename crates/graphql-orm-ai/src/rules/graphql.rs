use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, Enum, ErrorExtensions, InputObject, Object, SimpleObject};
use async_trait::async_trait;

use super::constraints::{
    AiRuleApprovalRequirement, AiRuleBudgetCeilings, AiRuleConstraints, AiRuleProviderCapability,
};
use super::resolution::AiResolvedRuleSet;
use crate::{
    AiError, AiProviderKindInput, AiScope, AiScopeInput, DataClassification, ProviderKind,
    ToolMaturity,
};

/// GraphQL classification ceiling. Secret material is deliberately absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiRuleClassificationInput {
    /// Public data only.
    Public,
    /// Internal data or lower.
    Internal,
    /// Confidential data or lower.
    Confidential,
    /// Restricted data or lower; secrets remain impossible.
    Restricted,
}

impl From<AiRuleClassificationInput> for DataClassification {
    fn from(value: AiRuleClassificationInput) -> Self {
        match value {
            AiRuleClassificationInput::Public => Self::Public,
            AiRuleClassificationInput::Internal => Self::Internal,
            AiRuleClassificationInput::Confidential => Self::Confidential,
            AiRuleClassificationInput::Restricted => Self::Restricted,
        }
    }
}

/// GraphQL tool-maturity ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiRuleToolMaturityInput {
    /// Read-only application tools.
    ReadOnly,
    /// Read-only tools plus AI-owned proposals.
    ProposalOnly,
    /// Explicitly registered supervised writes with independent approval.
    SupervisedWrite,
    /// Explicitly classified automatic mutations. Target policy and ordinary
    /// resolver authority remain independent mandatory gates.
    AutonomousWrite,
}

impl From<AiRuleToolMaturityInput> for ToolMaturity {
    fn from(value: AiRuleToolMaturityInput) -> Self {
        match value {
            AiRuleToolMaturityInput::ReadOnly => Self::ReadOnly,
            AiRuleToolMaturityInput::ProposalOnly => Self::ProposalOnly,
            AiRuleToolMaturityInput::SupervisedWrite => Self::SupervisedWrite,
            AiRuleToolMaturityInput::AutonomousWrite => Self::AutonomousWrite,
        }
    }
}

/// GraphQL budget ceilings for one exact rule layer.
///
/// Absence inherits the effective broader ceiling. Zero explicitly permits no
/// capacity in that dimension.
#[derive(Clone, Debug, Default, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiRuleBudgetInput {
    /// Optional maximum steps; absence inherits broader limits.
    pub maximum_steps: Option<i64>,
    /// Optional maximum duration seconds.
    pub maximum_duration_seconds: Option<i64>,
    /// Optional maximum output tokens.
    pub maximum_output_tokens: Option<i64>,
    /// Optional maximum cost microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Optional maximum provider calls.
    pub maximum_provider_calls: Option<i64>,
    /// Optional maximum tool units.
    pub maximum_tool_units: Option<i64>,
    /// Optional maximum provider-hosted web searches across one run.
    pub maximum_web_search_calls: Option<i64>,
    /// Optional maximum image units.
    pub maximum_image_units: Option<i64>,
}

/// GraphQL compare-and-swap input for one exact rule layer.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiRulePolicyInput {
    /// Exact application-defined scope.
    pub scope: AiScopeInput,
    /// Whether AI remains eligible at this layer.
    pub enabled: bool,
    /// Maximum model-facing classification.
    pub maximum_classification: AiRuleClassificationInput,
    /// Maximum tool maturity.
    pub maximum_tool_maturity: AiRuleToolMaturityInput,
    /// Minimum approval behavior.
    pub approval_requirement: AiRuleApprovalRequirement,
    /// Optional exact tool-fingerprint allowlist; absence inherits, empty
    /// denies every tool.
    pub allowed_tool_fingerprints: Option<Vec<String>>,
    /// Optional provider-family allowlist; absence inherits, empty denies all.
    pub allowed_provider_kinds: Option<Vec<AiProviderKindInput>>,
    /// Optional provider-capability allowlist; absence inherits.
    pub allowed_provider_capabilities: Option<Vec<AiRuleProviderCapability>>,
    /// Whether separately authorized provider retention remains eligible.
    pub allow_provider_retention: bool,
    /// Whether separately authorized BYOK profiles remain eligible.
    pub allow_byok: bool,
    /// Optional run ceilings.
    pub budget: AiRuleBudgetInput,
    /// Expected CAS version, absent only when creating the scope layer.
    pub expected_version: Option<i64>,
}

impl SetAiRulePolicyInput {
    pub(crate) fn into_scope_and_constraints(
        self,
    ) -> Result<(AiScope, AiRuleConstraints, Option<i64>), AiError> {
        let scope = self.scope.into();
        let constraints = AiRuleConstraints {
            enabled: self.enabled,
            maximum_classification: self.maximum_classification.into(),
            maximum_tool_maturity: self.maximum_tool_maturity.into(),
            approval_requirement: self.approval_requirement,
            allowed_tool_fingerprints: normalize_optional_set(
                self.allowed_tool_fingerprints,
                "tool fingerprints",
            )?,
            allowed_provider_kinds: normalize_optional_provider_kinds(self.allowed_provider_kinds)?,
            allowed_provider_capabilities: normalize_optional_set(
                self.allowed_provider_capabilities,
                "provider capabilities",
            )?,
            allow_provider_retention: self.allow_provider_retention,
            allow_byok: self.allow_byok,
            budget: AiRuleBudgetCeilings {
                maximum_steps: nonnegative(self.budget.maximum_steps)?,
                maximum_duration_seconds: nonnegative(self.budget.maximum_duration_seconds)?,
                maximum_output_tokens: nonnegative(self.budget.maximum_output_tokens)?,
                maximum_cost_microunits: nonnegative(self.budget.maximum_cost_microunits)?,
                maximum_provider_calls: nonnegative(self.budget.maximum_provider_calls)?,
                maximum_tool_units: nonnegative(self.budget.maximum_tool_units)?,
                maximum_web_search_calls: nonnegative(self.budget.maximum_web_search_calls)?,
                maximum_image_units: nonnegative(self.budget.maximum_image_units)?,
            },
        };
        constraints.validate().map_err(|_| {
            AiError::InvalidInput("invalid hierarchical rule constraints".to_owned())
        })?;
        if self.expected_version.is_some_and(|value| value < 0) {
            return Err(AiError::InvalidInput(
                "invalid hierarchical rule CAS version".to_owned(),
            ));
        }
        Ok((scope, constraints, self.expected_version))
    }
}

/// Redacted GraphQL view of one exact stored rule layer.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiRulePolicyView {
    /// Scope kind.
    pub scope_kind: String,
    /// Scope identifier.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Whether AI remains enabled at this layer.
    pub enabled: bool,
    /// Maximum classification.
    pub maximum_classification: String,
    /// Maximum tool maturity.
    pub maximum_tool_maturity: String,
    /// Minimum approval behavior.
    pub approval_requirement: String,
    /// Optional exact tool fingerprints.
    pub allowed_tool_fingerprints: Option<Vec<String>>,
    /// Optional provider kinds.
    pub allowed_provider_kinds: Option<Vec<String>>,
    /// Optional provider capabilities.
    pub allowed_provider_capabilities: Option<Vec<String>>,
    /// Whether provider retention remains eligible.
    pub allow_provider_retention: bool,
    /// Whether BYOK remains eligible.
    pub allow_byok: bool,
    /// Optional maximum steps.
    pub maximum_steps: Option<u64>,
    /// Optional maximum duration seconds.
    pub maximum_duration_seconds: Option<u64>,
    /// Optional maximum output tokens.
    pub maximum_output_tokens: Option<u64>,
    /// Optional maximum cost microunits.
    pub maximum_cost_microunits: Option<u64>,
    /// Optional maximum provider calls.
    pub maximum_provider_calls: Option<u64>,
    /// Optional maximum tool units.
    pub maximum_tool_units: Option<u64>,
    /// Optional maximum provider-hosted web searches across one run.
    pub maximum_web_search_calls: Option<u64>,
    /// Optional maximum image units.
    pub maximum_image_units: Option<u64>,
    /// CAS version.
    pub row_version: i64,
    /// Update timestamp in Unix seconds.
    pub updated_at: i64,
}

/// Authenticated GraphQL management and trusted runtime resolution service.
#[async_trait]
pub trait AiRulePolicyService: Send + Sync {
    /// Loads one redacted exact-scope layer.
    async fn policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiRulePolicyView>, AiError>;

    /// Creates or compare-and-swap updates one layer under deployment limits.
    async fn set_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiRulePolicyInput,
    ) -> Result<AiRulePolicyView, AiError>;

    /// Resolves and intersects the complete host-authored hierarchy.
    async fn resolve_for_run(
        &self,
        principal: &AuthPrincipal,
        target_scope: AiScope,
    ) -> Result<AiResolvedRuleSet, AiError>;
}

/// Composable redacted hierarchical-rule query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiRuleQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiRuleQueryRoot {
    /// Loads one redacted exact-scope rule layer.
    async fn ai_rule_policy(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
    ) -> async_graphql::Result<Option<AiRulePolicyView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        rule_service(context)?
            .policy(&principal, scope.into())
            .await
            .map_err(extend)
    }
}

/// Composable hierarchical-rule mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiRuleMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiRuleMutationRoot {
    /// Creates or compare-and-swap updates one exact rule layer.
    async fn set_ai_rule_policy(
        &self,
        context: &Context<'_>,
        input: SetAiRulePolicyInput,
    ) -> async_graphql::Result<AiRulePolicyView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        rule_service(context)?
            .set_policy(&principal, input)
            .await
            .map_err(extend)
    }
}

fn rule_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiRulePolicyService>> {
    context
        .data_opt::<Arc<dyn AiRulePolicyService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI rule policy service is missing".to_owned()).extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}

fn normalize_optional_set<T: Ord>(
    values: Option<Vec<T>>,
    field: &str,
) -> Result<Option<BTreeSet<T>>, AiError> {
    let Some(values) = values else {
        return Ok(None);
    };
    let original_len = values.len();
    let values = values.into_iter().collect::<BTreeSet<_>>();
    if values.len() != original_len {
        return Err(AiError::InvalidInput(format!(
            "duplicate hierarchical rule {field}"
        )));
    }
    Ok(Some(values))
}

fn normalize_optional_provider_kinds(
    values: Option<Vec<AiProviderKindInput>>,
) -> Result<Option<BTreeSet<ProviderKind>>, AiError> {
    normalize_optional_set(
        values.map(|values| {
            values
                .into_iter()
                .map(|value| match value {
                    AiProviderKindInput::OpenAi => ProviderKind::OpenAi,
                    AiProviderKindInput::Anthropic => ProviderKind::Anthropic,
                    AiProviderKindInput::Xai => ProviderKind::Xai,
                    AiProviderKindInput::Ollama => ProviderKind::Ollama,
                    AiProviderKindInput::OpenAiCompatible => ProviderKind::OpenAiCompatible,
                    AiProviderKindInput::LocalHarness => ProviderKind::LocalHarness,
                    AiProviderKindInput::ChatCompletions => ProviderKind::ChatCompletions,
                })
                .collect()
        }),
        "provider kinds",
    )
}

fn nonnegative(value: Option<i64>) -> Result<Option<u64>, AiError> {
    value
        .map(|value| {
            u64::try_from(value)
                .map_err(|_| AiError::InvalidInput("negative hierarchical rule budget".to_owned()))
        })
        .transpose()
}
