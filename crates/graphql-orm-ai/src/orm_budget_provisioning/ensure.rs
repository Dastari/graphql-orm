use super::identity::deployment_budget_policy_id;
use super::types::{
    AI_DEPLOYMENT_ACTOR_KIND, AI_DEPLOYMENT_BUDGET_POLICY_ACTION, AiDeploymentBudgetPolicy,
    AiDeploymentBudgetPolicyOutcome, DEPLOYMENT_BUDGET_POLICY_REASON, OrmAiBudgetPolicyProvisioner,
};
use crate::orm_configuration::{
    AuditFact, budget_policy_view, insert_audit, normalize_and_validate_budget_policy_input,
    scope_key, validate_scope,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiBudgetPolicyRecord, AiBudgetPolicyRecordWhereInput, CreateAiBudgetPolicyRecordInput,
};
use crate::{AiError, AiScopeInput, UpsertAiBudgetPolicyInput};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};

const MAXIMUM_ENSURE_ATTEMPTS: usize = 3;

impl OrmAiBudgetPolicyProvisioner {
    /// Ensures the deployment policy exists.
    ///
    /// Creates it with one redacted `ai.budget_policy.provision` audit fact
    /// (actor kind `deployment`, subject = actor) in the same transaction, or
    /// reports it unchanged or diverged without writing.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an invalid scope, principal filter
    /// or ceiling (absent, negative or above the management maximum) and when
    /// the scope already holds the maximum number of policies.
    /// [`AiError::PersistenceFailed`] reports a stored row whose identity does
    /// not match its derived ID. [`AiError::Conflict`] is returned only if
    /// concurrent creation could not be resolved within a bounded retry.
    pub async fn ensure_budget_policy(
        &self,
        policy: AiDeploymentBudgetPolicy,
    ) -> Result<AiDeploymentBudgetPolicyOutcome, AiError> {
        validate_scope(&policy.scope)?;
        let mut input = UpsertAiBudgetPolicyInput {
            id: None,
            scope: AiScopeInput {
                kind: policy.scope.kind.clone(),
                id: policy.scope.id.clone(),
                tenant_id: policy.scope.tenant_id.clone(),
            },
            principal_kind: policy.principal_kind,
            principal_subject: policy.principal_subject,
            interval: policy.interval,
            maximum_input_tokens: policy.maximum_input_tokens,
            maximum_output_tokens: policy.maximum_output_tokens,
            maximum_tool_units: policy.maximum_tool_units,
            maximum_image_units: policy.maximum_image_units,
            maximum_cost_microunits: policy.maximum_cost_microunits,
            maximum_runs: policy.maximum_runs,
            enabled: policy.enabled,
            expected_version: None,
        };
        normalize_and_validate_budget_policy_input(&mut input, self.limits.maximum_ceiling())?;
        let scope = policy.scope;
        let exact_scope_key = scope_key(&scope);
        let id = deployment_budget_policy_id(
            self.actor.as_str(),
            &exact_scope_key,
            input.principal_kind.as_deref(),
            input.principal_subject.as_deref(),
            input.interval.as_str(),
        );
        let maximum_policies = i64::try_from(self.limits.maximum_policies_per_scope())
            .map_err(|_| AiError::InvalidConfiguration("invalid policy limit".to_owned()))?;
        for attempt in 1..=MAXIMUM_ENSURE_ATTEMPTS {
            let actor = self.actor.as_str().to_owned();
            let input = input.clone();
            let scope = scope.clone();
            let exact_scope_key = exact_scope_key.clone();
            let result = self
                .database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        if let Some(current) = tx
                            .find_by_id::<AiBudgetPolicyRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            if current.provisioned_by.as_deref() != Some(actor.as_str())
                                || current.scope_key != exact_scope_key
                                || current.scope_kind != scope.kind
                                || current.scope_id != scope.id
                                || current.tenant_id != scope.tenant_id
                                || current.principal_kind != input.principal_kind
                                || current.principal_subject != input.principal_subject
                                || current.interval_kind != input.interval.as_str()
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            return Ok(if same_values(&current, &input) {
                                Outcome::Unchanged(current)
                            } else {
                                Outcome::Diverged(current)
                            });
                        }
                        let count = tx
                            .query::<AiBudgetPolicyRecord>()
                            .filter(AiBudgetPolicyRecordWhereInput {
                                scope_key: Some(StringFilter {
                                    eq: Some(exact_scope_key.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .count()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if count >= maximum_policies {
                            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
                        }
                        let record = tx
                            .insert::<AiBudgetPolicyRecord>(CreateAiBudgetPolicyRecordInput {
                                id,
                                provisioned_by: Some(actor.clone()),
                                scope_key: exact_scope_key,
                                scope_kind: scope.kind,
                                scope_id: scope.id,
                                tenant_id: scope.tenant_id,
                                principal_kind: input.principal_kind,
                                principal_subject: input.principal_subject,
                                interval_kind: input.interval.as_str().to_owned(),
                                maximum_input_tokens: input.maximum_input_tokens,
                                maximum_output_tokens: input.maximum_output_tokens,
                                maximum_tool_units: input.maximum_tool_units,
                                maximum_image_units: input.maximum_image_units,
                                maximum_cost_microunits: input.maximum_cost_microunits,
                                maximum_runs: input.maximum_runs,
                                enabled: input.enabled,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                        insert_audit(
                            tx,
                            AuditFact {
                                actor_principal_kind: AI_DEPLOYMENT_ACTOR_KIND,
                                actor_subject: &actor,
                                action: AI_DEPLOYMENT_BUDGET_POLICY_ACTION,
                                resource_kind: "budget_policy",
                                resource_reference: &record.id.to_string(),
                                outcome: "allowed",
                                reason_code: DEPLOYMENT_BUDGET_POLICY_REASON,
                                policy_version: Some(record.row_version.to_string()),
                            },
                        )
                        .await?;
                        Ok(Outcome::Created(record))
                    })
                })
                .await;
            match result {
                Ok(Outcome::Created(record)) => {
                    return Ok(AiDeploymentBudgetPolicyOutcome::Created(
                        budget_policy_view(&record),
                    ));
                }
                Ok(Outcome::Unchanged(record)) => {
                    return Ok(AiDeploymentBudgetPolicyOutcome::Unchanged(
                        budget_policy_view(&record),
                    ));
                }
                Ok(Outcome::Diverged(record)) => {
                    return Ok(AiDeploymentBudgetPolicyOutcome::Diverged(
                        budget_policy_view(&record),
                    ));
                }
                // A concurrent ensure inserted the same derived ID first; the
                // next attempt reads it.
                Err(error) if attempt < MAXIMUM_ENSURE_ATTEMPTS && is_concurrent_insert(&error) => {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::Conflict)
    }
}

enum Outcome {
    Created(AiBudgetPolicyRecord),
    Unchanged(AiBudgetPolicyRecord),
    Diverged(AiBudgetPolicyRecord),
}

fn is_concurrent_insert(error: &TransactionError) -> bool {
    matches!(error, TransactionError::Retryable(_))
        || matches!(
            error.public_error().code,
            OrmErrorCode::Conflict | OrmErrorCode::ConstraintViolation
        )
}

fn same_values(current: &AiBudgetPolicyRecord, input: &UpsertAiBudgetPolicyInput) -> bool {
    current.maximum_input_tokens == input.maximum_input_tokens
        && current.maximum_output_tokens == input.maximum_output_tokens
        && current.maximum_tool_units == input.maximum_tool_units
        && current.maximum_image_units == input.maximum_image_units
        && current.maximum_cost_microunits == input.maximum_cost_microunits
        && current.maximum_runs == input.maximum_runs
        && current.enabled == input.enabled
}
