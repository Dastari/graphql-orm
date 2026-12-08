use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, RecentMfaPolicy};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_support::{map_orm, map_transaction, principal_kind};
use crate::persistence::{
    AiAuditEventRecord, AiScopePolicyRecord, AiScopePolicyRecordWhereInput,
    CreateAiAuditEventRecordInput, CreateAiScopePolicyRecordInput, UpdateAiScopePolicyRecordInput,
};
use crate::{
    AiAppliedRuleLayer, AiError, AiResolvedRuleSet, AiRuleAccessPolicy, AiRuleAction,
    AiRuleDeploymentLimits, AiRuleHierarchyResolver, AiRulePolicyService, AiRulePolicyView,
    AiScope, SetAiRulePolicyInput,
};

use super::storage::{parse_record, rule_view, stored_policy_value};
use super::support::{
    maturity_value, rule_policy_id, validate_hierarchy, validate_record_identity, validate_scope,
};

/// Concrete generated-ORM-only hierarchical rule service.
///
/// Scope lineage remains application-defined through
/// [`AiRuleHierarchyResolver`]. Every configured layer is current-principal
/// authorized and intersected with immutable deployment limits. The resolved
/// value grants no capability and must still be combined with ordinary tool,
/// resolver, egress, provider, approval, and budget authorization.
#[derive(Clone)]
pub struct OrmAiRulePolicyService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiRuleAccessPolicy>,
    hierarchy_resolver: Arc<dyn AiRuleHierarchyResolver>,
    recent_mfa_policy: RecentMfaPolicy,
    clock: Arc<dyn Clock>,
    limits: AiRuleDeploymentLimits,
}

impl OrmAiRulePolicyService {
    /// Creates a fail-closed hierarchical rule service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiRuleAccessPolicy>,
        hierarchy_resolver: Arc<dyn AiRuleHierarchyResolver>,
        recent_mfa_policy: RecentMfaPolicy,
        clock: Arc<dyn Clock>,
        limits: AiRuleDeploymentLimits,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            access_policy,
            hierarchy_resolver,
            recent_mfa_policy,
            clock,
            limits,
        }
    }

    /// Returns the underlying ORM handle for host schema wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    async fn require_access(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiRuleAction,
    ) -> Result<(), AiError> {
        validate_scope(scope)?;
        if self
            .access_policy
            .can_access_rule(principal, scope, action)
            .await
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    fn require_recent_mfa(&self, principal: &AuthPrincipal) -> Result<(), AiError> {
        let user = principal.as_user().ok_or(AiError::RecentMfaRequired)?;
        self.recent_mfa_policy
            .evaluate(user, self.clock.as_ref())
            .map_err(|_| AiError::RecentMfaRequired)
    }

    async fn load_exact(&self, scope: &AiScope) -> Result<Option<AiScopePolicyRecord>, AiError> {
        AiScopePolicyRecord::find_by_id(&self.database, &rule_policy_id(scope))
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))
    }
}

#[async_trait]
impl AiRulePolicyService for OrmAiRulePolicyService {
    async fn policy(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Option<AiRulePolicyView>, AiError> {
        self.require_access(principal, &scope, AiRuleAction::Read)
            .await?;
        self.load_exact(&scope)
            .await?
            .map(|record| rule_view(&record, &scope))
            .transpose()
    }

    async fn set_policy(
        &self,
        principal: &AuthPrincipal,
        input: SetAiRulePolicyInput,
    ) -> Result<AiRulePolicyView, AiError> {
        let (scope, constraints, expected_version) = input.into_scope_and_constraints()?;
        self.require_access(principal, &scope, AiRuleAction::Manage)
            .await?;
        self.require_recent_mfa(principal)?;
        if !constraints.is_no_broader_than(self.limits.ceiling())? {
            return Err(AiError::InvalidInput(
                "scope rule exceeds immutable deployment limits".to_owned(),
            ));
        }
        let id = rule_policy_id(&scope);
        let capabilities = stored_policy_value(&scope, &constraints)?;
        let maximum_tool_maturity = maturity_value(constraints.maximum_tool_maturity).to_owned();
        let actor_kind = principal_kind(principal);
        let actor_subject = principal.subject().to_owned();
        let scope_for_tx = scope.clone();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiScopePolicyRecord>(&id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let record = match (current, expected_version) {
                        (None, None) => tx
                            .insert::<AiScopePolicyRecord>(CreateAiScopePolicyRecordInput {
                                id,
                                scope_kind: scope_for_tx.kind.clone(),
                                scope_id: scope_for_tx.id.clone(),
                                tenant_id: scope_for_tx.tenant_id.clone(),
                                enabled: constraints.enabled,
                                maximum_tool_maturity,
                                capabilities,
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                        (Some(current), Some(expected)) => {
                            validate_record_identity(&current, &scope_for_tx)?;
                            let update = tx
                                .compare_and_swap::<AiScopePolicyRecord>(
                                    &id,
                                    expected,
                                    AiScopePolicyRecordWhereInput::default(),
                                    UpdateAiScopePolicyRecordInput {
                                        enabled: Some(constraints.enabled),
                                        maximum_tool_maturity: Some(maximum_tool_maturity),
                                        capabilities: Some(capabilities),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            match update {
                                ConditionalUpdateOutcome::Updated(record) => record,
                                ConditionalUpdateOutcome::NotFound
                                | ConditionalUpdateOutcome::Conflict => {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                        }
                        (None, Some(_)) => return Err(OrmPublicError::not_found()),
                        (Some(_), None) => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: actor_kind,
                        actor_subject,
                        action: "ai.rule_policy.set".to_owned(),
                        resource_kind: "ai_rule_policy".to_owned(),
                        resource_reference: id.to_string(),
                        outcome: "allowed".to_owned(),
                        reason_code: "hierarchical_rule_narrowed".to_owned(),
                        correlation_id: Uuid::new_v4().to_string(),
                        causation_id: None,
                        policy_version: Some(record.row_version.to_string()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(record)
                })
            })
            .await
            .map_err(map_transaction)?;
        rule_view(&record, &scope)
    }

    async fn resolve_for_run(
        &self,
        principal: &AuthPrincipal,
        target_scope: AiScope,
    ) -> Result<AiResolvedRuleSet, AiError> {
        validate_scope(&target_scope)?;
        let hierarchy = self
            .hierarchy_resolver
            .hierarchy(principal, &target_scope)
            .await?;
        validate_hierarchy(&hierarchy, &target_scope, &self.limits)?;
        for scope in &hierarchy {
            self.require_access(principal, scope, AiRuleAction::ResolveForRun)
                .await?;
        }
        let lookups = hierarchy
            .iter()
            .map(|scope| (rule_policy_id(scope), scope.clone()))
            .collect::<Vec<_>>();
        let records = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let mut records = Vec::with_capacity(lookups.len());
                    for (id, scope) in lookups {
                        let record = tx
                            .find_by_id::<AiScopePolicyRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        validate_record_identity(&record, &scope)?;
                        records.push((record, scope));
                    }
                    Ok(records)
                })
            })
            .await
            .map_err(map_transaction)?;
        let mut effective = self.limits.ceiling().clone();
        let mut applied_layers = Vec::with_capacity(records.len());
        for (record, scope) in records {
            let constraints = parse_record(&record, &scope)?;
            if !constraints.is_no_broader_than(self.limits.ceiling())? {
                return Err(AiError::InvalidConfiguration(
                    "stored scope rule exceeds deployment limits".to_owned(),
                ));
            }
            effective = effective.narrow(&constraints)?;
            applied_layers.push(AiAppliedRuleLayer {
                scope,
                row_version: record.row_version,
            });
        }
        AiResolvedRuleSet::new(target_scope, effective, applied_layers)
    }
}
