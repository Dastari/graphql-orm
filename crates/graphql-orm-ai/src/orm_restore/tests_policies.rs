//! Unit tests for budget- and pricing-policy restore audits.

use graphql_orm::prelude::{Database, SqliteBackend};
use uuid::Uuid;

use super::tests_support::{
    database, policy_audit_limits, seed_budget_policy, seed_pricing_audit, seed_pricing_policy,
};
use super::{AiRestorePolicyAuditLimits, OrmAiRestoreFactCollector};
use crate::persistence::{AiAuditEventRecord, AiBudgetPolicyRecord};
use crate::{
    AiBudgetAmounts, AiBudgetPolicyManagementLimits, AiPricingCatalogManagementLimits,
    AiRestoreAuditKind, AiRestoreAuditStatus, AiScope,
};

#[tokio::test]
async fn configured_policy_audits_complete_and_bind_deployment_limits() {
    let database = database().await;
    seed_budget_policy(&database, None, 100_000).await;
    seed_pricing_policy(&database, 10_000, "user", true).await;
    let limits = policy_audit_limits(10, 10, 10);
    let collected = OrmAiRestoreFactCollector::new(database.clone())
        .with_policy_audits(limits)
        .collect("module-fingerprint")
        .await
        .expect("policy graphs should collect");

    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(collected.facts().invalid_budget_policy_count, 0);
    assert_eq!(collected.facts().invalid_pricing_policy_count, 0);
    let plan = crate::AiRestoreReconciler::new("module-fingerprint")
        .plan_collected(&collected)
        .expect("policy-complete plan should hash");
    assert_eq!(plan.plan().fatal_issue_count(), 13);
    let repeated = OrmAiRestoreFactCollector::new(database.clone())
        .with_policy_audits(limits)
        .collect("module-fingerprint")
        .await
        .expect("same-timestamp policy rows should collect deterministically");
    assert_eq!(collected.digest(), repeated.digest());

    let wider_pricing = AiPricingCatalogManagementLimits::new(2_000_000, 2_000_000, 10)
        .expect("wider test pricing limits should validate")
        .with_maximum_builtin_tool_microunits_per_call(2_000_000);
    let changed_limits =
        AiRestorePolicyAuditLimits::new(limits.budget_management(), wider_pricing, 10, 10, 10)
            .expect("changed policy limits should validate");
    let changed = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(changed_limits)
        .collect("module-fingerprint")
        .await
        .expect("changed deployment limits should collect");
    assert_ne!(collected.digest(), changed.digest());
}

#[tokio::test]
async fn provisioned_budget_policies_require_their_derived_id_and_one_creation_audit() {
    let database = database().await;
    let limits = policy_audit_limits(10, 10, 100);
    let provisioner = crate::OrmAiBudgetPolicyProvisioner::new(
        database.clone(),
        crate::AiDeploymentActor::new("config-file").unwrap(),
        limits.budget_management(),
    );
    let created = provisioner
        .ensure_budget_policy(crate::AiDeploymentBudgetPolicy {
            scope: AiScope::new("project", "restore-project").with_tenant_id("tenant-1"),
            principal_kind: None,
            principal_subject: None,
            interval: crate::AiBudgetIntervalInput::Month,
            maximum_input_tokens: Some(1_000),
            maximum_output_tokens: None,
            maximum_tool_units: None,
            maximum_image_units: None,
            maximum_cost_microunits: Some(0),
            maximum_runs: Some(10),
            enabled: true,
        })
        .await
        .unwrap();
    let policy_id = created.policy().id;
    seed_budget_policy(&database, None, 100).await;
    let invalid = |database: Database<SqliteBackend>| async move {
        let collected = OrmAiRestoreFactCollector::new(database)
            .with_policy_audits(limits)
            .collect("module-fingerprint")
            .await
            .expect("policy graphs should collect");
        let complete = collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies)
            == Some(&AiRestoreAuditStatus::Complete);
        (collected.facts().invalid_budget_policy_count, complete)
    };
    assert_eq!(invalid(database.clone()).await, (0, true));

    // A row claiming deployment provenance without its derived ID or audit.
    AiBudgetPolicyRecord::insert(
        &database,
        crate::persistence::CreateAiBudgetPolicyRecordInput {
            id: uuid::Uuid::new_v4(),
            provisioned_by: Some("config-file".to_owned()),
            scope_key: crate::ai_scope_key(&AiScope::new("project", "forged")),
            scope_kind: "project".to_owned(),
            scope_id: "forged".to_owned(),
            tenant_id: None,
            principal_kind: None,
            principal_subject: None,
            interval_kind: "day".to_owned(),
            maximum_input_tokens: Some(1),
            maximum_output_tokens: None,
            maximum_tool_units: None,
            maximum_image_units: None,
            maximum_cost_microunits: None,
            maximum_runs: None,
            enabled: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(invalid(database.clone()).await.0, 1);

    // A second creation fact for the genuine row makes it ambiguous too.
    AiAuditEventRecord::insert(
        &database,
        crate::persistence::CreateAiAuditEventRecordInput {
            actor_principal_kind: crate::AI_DEPLOYMENT_ACTOR_KIND.to_owned(),
            actor_subject: "config-file".to_owned(),
            action: crate::AI_DEPLOYMENT_BUDGET_POLICY_ACTION.to_owned(),
            resource_kind: "budget_policy".to_owned(),
            resource_reference: policy_id.to_string(),
            outcome: "allowed".to_owned(),
            reason_code: "deployment_budget_policy_created".to_owned(),
            correlation_id: uuid::Uuid::new_v4().to_string(),
            causation_id: None,
            policy_version: Some("0".to_owned()),
        },
    )
    .await
    .unwrap();
    assert_eq!(invalid(database).await.0, 2);
}

#[tokio::test]
async fn provisioned_policy_audits_do_not_depend_on_the_global_audit_scan_bound() {
    let database = database().await;
    // One audit event fits the global scan; provisioning facts are
    // collected separately and still validate the provisioned row.
    let limits = policy_audit_limits(10, 10, 1);
    crate::OrmAiBudgetPolicyProvisioner::new(
        database.clone(),
        crate::AiDeploymentActor::new("config-file").unwrap(),
        limits.budget_management(),
    )
    .ensure_budget_policy(crate::AiDeploymentBudgetPolicy {
        scope: AiScope::new("project", "restore-project").with_tenant_id("tenant-1"),
        principal_kind: None,
        principal_subject: None,
        interval: crate::AiBudgetIntervalInput::Day,
        maximum_input_tokens: Some(1_000),
        maximum_output_tokens: None,
        maximum_tool_units: None,
        maximum_image_units: None,
        maximum_cost_microunits: None,
        maximum_runs: Some(10),
        enabled: true,
    })
    .await
    .unwrap();
    for index in 0..3 {
        AiAuditEventRecord::insert(
            &database,
            crate::persistence::CreateAiAuditEventRecordInput {
                actor_principal_kind: "user".to_owned(),
                actor_subject: "restore-user".to_owned(),
                action: "ai.retention_policy.set".to_owned(),
                resource_kind: "retention_policy".to_owned(),
                resource_reference: format!("unrelated-{index}"),
                outcome: "allowed".to_owned(),
                reason_code: "unrelated".to_owned(),
                correlation_id: uuid::Uuid::new_v4().to_string(),
                causation_id: None,
                policy_version: None,
            },
        )
        .await
        .unwrap();
    }
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(limits)
        .collect("module-fingerprint")
        .await
        .expect("policy graphs should collect");
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(collected.facts().invalid_budget_policy_count, 0);
}

#[tokio::test]
async fn policy_corruption_and_missing_creation_audit_are_invalid() {
    let database = database().await;
    seed_budget_policy(&database, Some("wrong-scope-key"), 2_000_000).await;
    seed_pricing_policy(&database, 2_000_000, "user", false).await;
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(policy_audit_limits(10, 10, 10))
        .collect("module-fingerprint")
        .await
        .expect("invalid policy rows should be represented safely");

    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies),
        Some(&AiRestoreAuditStatus::Invalid { count: 1 })
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::Invalid { count: 1 })
    );
    assert_eq!(collected.facts().invalid_budget_policy_count, 1);
    assert_eq!(collected.facts().invalid_pricing_policy_count, 1);
}

#[tokio::test]
async fn malformed_creator_duplicate_and_orphan_pricing_audits_are_invalid() {
    let database = database().await;
    let malformed = seed_pricing_policy(&database, 10_000, "bogus\0kind", true).await;
    seed_pricing_audit(&database, &malformed, "bogus\0kind").await;
    seed_pricing_audit(&database, &format!("pricing:{}", Uuid::new_v4()), "user").await;
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(policy_audit_limits(10, 10, 10))
        .collect("module-fingerprint")
        .await
        .expect("corrupt pricing audit graph should remain inspectable");

    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );
    assert_eq!(collected.facts().invalid_pricing_policy_count, 2);
}

#[tokio::test]
async fn policy_scope_and_route_cardinality_are_integrity_failures() {
    let database = database().await;
    seed_budget_policy(&database, None, 100_000).await;
    seed_budget_policy(&database, None, 100_000).await;
    seed_pricing_policy(&database, 10_000, "user", true).await;
    seed_pricing_policy(&database, 10_000, "user", true).await;
    let budget = AiBudgetPolicyManagementLimits::new(
        AiBudgetAmounts {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            tool_units: 1_000_000,
            image_units: 1_000_000,
            cost_microunits: 1_000_000,
            runs: 1_000_000,
        },
        1,
    )
    .expect("cardinality budget limits should validate");
    let pricing = AiPricingCatalogManagementLimits::new(1_000_000, 1_000_000, 1)
        .expect("cardinality pricing limits should validate")
        .with_maximum_builtin_tool_microunits_per_call(1_000_000);
    let limits = AiRestorePolicyAuditLimits::new(budget, pricing, 10, 10, 10)
        .expect("cardinality audit limits should validate");
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(limits)
        .collect("module-fingerprint")
        .await
        .expect("over-cardinality policy graphs should remain inspectable");

    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::Invalid { count: 2 })
    );
}

#[tokio::test]
async fn policy_audit_bounds_never_return_partial_success() {
    let database = database().await;
    seed_budget_policy(&database, None, 100_000).await;
    seed_budget_policy(&database, None, 100_000).await;
    seed_pricing_policy(&database, 10_000, "user", true).await;
    seed_pricing_policy(&database, 10_000, "user", true).await;
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(policy_audit_limits(1, 1, 10))
        .collect("module-fingerprint")
        .await
        .expect("bounded policy collection should remain inspectable");

    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies),
        Some(&AiRestoreAuditStatus::LimitExceeded)
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::LimitExceeded)
    );
    assert_eq!(collected.facts().invalid_budget_policy_count, 0);
    assert_eq!(collected.facts().invalid_pricing_policy_count, 0);
}

#[tokio::test]
async fn pricing_audit_bound_applies_to_the_complete_audit_history_scan() {
    let database = database().await;
    seed_pricing_policy(&database, 10_000, "user", true).await;
    for index in 0..2 {
        AiAuditEventRecord::insert(
            &database,
            crate::persistence::CreateAiAuditEventRecordInput {
                actor_principal_kind: "user".to_owned(),
                actor_subject: "restore-admin".to_owned(),
                action: "ai.unrelated.audit".to_owned(),
                resource_kind: "unrelated".to_owned(),
                resource_reference: format!("unrelated-{index}"),
                outcome: "allowed".to_owned(),
                reason_code: "unrelated".to_owned(),
                correlation_id: Uuid::new_v4().to_string(),
                causation_id: None,
                policy_version: None,
            },
        )
        .await
        .expect("unrelated audit should insert");
    }
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_policy_audits(policy_audit_limits(10, 10, 2))
        .collect("module-fingerprint")
        .await
        .expect("whole-history bound should remain inspectable");

    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::LimitExceeded)
    );
    assert_eq!(collected.facts().invalid_pricing_policy_count, 0);
}
