//! Bounded budget- and pricing-policy audit row queries for restore collection.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{MutationContext, OrderDirection};

use super::super::facts::CollectedPolicyRows;
use super::super::limits::AiRestorePolicyAuditLimits;
use super::super::support::{RestoreRowBudget, collect_rows};
use crate::AiOrmBackend;
use crate::persistence::{
    AiAuditEventRecord, AiAuditEventRecordOrderByInput, AiAuditEventRecordWhereInput,
    AiBudgetPolicyRecord, AiBudgetPolicyRecordOrderByInput, AiPricingPolicyRecord,
    AiPricingPolicyRecordOrderByInput,
};

pub(super) async fn collect_policy_rows<'tx>(
    tx: &mut MutationContext<'tx, AiOrmBackend>,
    row_budget: &mut RestoreRowBudget,
    policy_limits: AiRestorePolicyAuditLimits,
) -> Result<CollectedPolicyRows, OrmPublicError> {
    let budget_policies = collect_rows(
        tx,
        row_budget,
        policy_limits.maximum_budget_policies(),
        |tx| {
            tx.query::<AiBudgetPolicyRecord>()
                .order_by(AiBudgetPolicyRecordOrderByInput {
                    updated_at: Some(OrderDirection::Asc),
                })
        },
    )
    .await?;
    let pricing_policies = collect_rows(
        tx,
        row_budget,
        policy_limits.maximum_pricing_policies(),
        |tx| {
            tx.query::<AiPricingPolicyRecord>()
                .order_by(AiPricingPolicyRecordOrderByInput {
                    created_at: Some(OrderDirection::Asc),
                })
        },
    )
    .await?;
    let pricing_audits = collect_rows(tx, row_budget, policy_limits.maximum_audit_events(), |tx| {
        tx.query::<AiAuditEventRecord>()
            .order_by(AiAuditEventRecordOrderByInput {
                created_at: Some(OrderDirection::Asc),
            })
    })
    .await?;
    // Provisioning facts are collected by action, bounded by
    // the budget-policy limit (one fact per provisioned row),
    // independently of the global audit scan.
    let budget_provision_audits = collect_rows(
        tx,
        row_budget,
        policy_limits.maximum_budget_policies(),
        |tx| {
            tx.query::<AiAuditEventRecord>()
                .filter(AiAuditEventRecordWhereInput {
                    action: Some(graphql_orm::graphql::filters::StringFilter {
                        eq: Some(crate::AI_DEPLOYMENT_BUDGET_POLICY_ACTION.to_owned()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .order_by(AiAuditEventRecordOrderByInput {
                    created_at: Some(OrderDirection::Asc),
                })
        },
    )
    .await?;
    Ok(CollectedPolicyRows {
        limits: policy_limits,
        budget_policies,
        pricing_policies,
        pricing_audits,
        budget_provision_audits,
    })
}
