use std::collections::BTreeSet;

use time::OffsetDateTime;

use super::{
    AiAgentRuleResolution, AiAppliedRuleLayer, AiResolvedRuleSet, AiRuleApprovalRequirement,
    AiRuleBudgetCeilings, AiRuleConstraints, AiRuleProviderCapability, AiRuleRunUsage,
};
use crate::{AiError, AiScope, DataClassification, ProviderKind, ToolMaturity};

fn rules() -> AiResolvedRuleSet {
    AiResolvedRuleSet::new(
        AiScope::new("test", "rule-usage"),
        AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Internal,
            maximum_tool_maturity: ToolMaturity::ReadOnly,
            approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: false,
            allow_byok: false,
            budget: AiRuleBudgetCeilings {
                maximum_steps: Some(2),
                maximum_duration_seconds: Some(10),
                maximum_output_tokens: Some(100),
                maximum_cost_microunits: Some(1_000),
                maximum_provider_calls: Some(1),
                maximum_tool_units: Some(2),
                maximum_web_search_calls: Some(1),
                maximum_image_units: Some(1),
            },
        },
        Vec::new(),
    )
    .expect("test rules should validate")
}

fn resolution(at: i64) -> AiAgentRuleResolution {
    AiAgentRuleResolution::new(
        rules(),
        OffsetDateTime::from_unix_timestamp(at).expect("test time should validate"),
    )
    .expect("test rule resolution should validate")
}

#[test]
fn resolved_rule_factory_canonicalizes_empty_and_versioned_lineage() {
    let scope = AiScope::new("project", "project-1").with_tenant_id("tenant-1");
    let constraints = rules().constraints().clone();
    let first = AiResolvedRuleSet::new(scope.clone(), constraints.clone(), Vec::new())
        .expect("empty immutable lineage should validate");
    let repeated = AiResolvedRuleSet::new(scope.clone(), constraints.clone(), Vec::new())
        .expect("identical immutable lineage should validate");
    let versioned = AiResolvedRuleSet::new(
        scope.clone(),
        constraints.clone(),
        vec![AiAppliedRuleLayer {
            scope: scope.clone(),
            row_version: 1,
        }],
    )
    .expect("versioned lineage should validate");
    let changed = AiResolvedRuleSet::new(
        scope.clone(),
        constraints,
        vec![AiAppliedRuleLayer {
            scope,
            row_version: 2,
        }],
    )
    .expect("changed versioned lineage should validate");

    assert_eq!(first.fingerprint(), repeated.fingerprint());
    assert_ne!(first.fingerprint(), versioned.fingerprint());
    assert_ne!(versioned.fingerprint(), changed.fingerprint());
}

#[test]
fn resolved_rule_fingerprint_binds_each_target_scope_dimension() {
    let constraints = rules().constraints().clone();
    let scopes = [
        AiScope::new("project", "project-1").with_tenant_id("tenant-1"),
        AiScope::new("workspace", "project-1").with_tenant_id("tenant-1"),
        AiScope::new("project", "project-2").with_tenant_id("tenant-1"),
        AiScope::new("project", "project-1").with_tenant_id("tenant-2"),
    ];
    let fingerprints = scopes
        .into_iter()
        .map(|scope| {
            AiResolvedRuleSet::new(scope, constraints.clone(), Vec::new())
                .expect("target scope should validate")
                .fingerprint()
                .to_owned()
        })
        .collect::<BTreeSet<_>>();

    assert_eq!(fingerprints.len(), 4);
}

#[test]
fn resolved_rule_fingerprint_binds_every_effective_constraint_dimension() {
    let scope = AiScope::new("project", "project-1").with_tenant_id("tenant-1");
    let base = rules().constraints().clone();
    let mut variants = Vec::new();

    let mut changed = base.clone();
    changed.enabled = false;
    variants.push(changed);
    let mut changed = base.clone();
    changed.maximum_classification = DataClassification::Public;
    variants.push(changed);
    let mut changed = base.clone();
    changed.maximum_tool_maturity = ToolMaturity::ProposalOnly;
    variants.push(changed);
    let mut changed = base.clone();
    changed.approval_requirement = AiRuleApprovalRequirement::OneShotForAllApplicationTools;
    variants.push(changed);
    let mut changed = base.clone();
    changed.allowed_tool_fingerprints = Some(BTreeSet::new());
    variants.push(changed);
    let mut changed = base.clone();
    changed.allowed_provider_kinds = Some(BTreeSet::from([ProviderKind::OpenAi]));
    variants.push(changed);
    let mut changed = base.clone();
    changed.allowed_provider_capabilities =
        Some(BTreeSet::from([AiRuleProviderCapability::Streaming]));
    variants.push(changed);
    let mut changed = base.clone();
    changed.allow_provider_retention = true;
    variants.push(changed);
    let mut changed = base.clone();
    changed.allow_byok = true;
    variants.push(changed);

    for (field, value) in [
        ("steps", 3),
        ("duration", 11),
        ("output_tokens", 101),
        ("cost", 1_001),
        ("provider_calls", 2),
        ("tool_units", 3),
        ("image_units", 2),
    ] {
        let mut changed = base.clone();
        match field {
            "steps" => changed.budget.maximum_steps = Some(value),
            "duration" => changed.budget.maximum_duration_seconds = Some(value),
            "output_tokens" => changed.budget.maximum_output_tokens = Some(value),
            "cost" => changed.budget.maximum_cost_microunits = Some(value),
            "provider_calls" => changed.budget.maximum_provider_calls = Some(value),
            "tool_units" => changed.budget.maximum_tool_units = Some(value),
            "image_units" => changed.budget.maximum_image_units = Some(value),
            _ => unreachable!("test names every budget dimension"),
        }
        variants.push(changed);
    }

    let base_rules = AiResolvedRuleSet::new(scope.clone(), base, Vec::new())
        .expect("base resolved rules should validate");
    let mut fingerprints = BTreeSet::from([base_rules.fingerprint().to_owned()]);
    for constraints in variants {
        let resolved = AiResolvedRuleSet::new(scope.clone(), constraints, Vec::new())
            .expect("changed resolved rules should validate");
        assert_ne!(base_rules.fingerprint(), resolved.fingerprint());
        assert!(fingerprints.insert(resolved.fingerprint().to_owned()));
    }
}

#[test]
fn resolved_rule_factory_rejects_forged_layer_evidence() {
    let scope = AiScope::new("project", "project-1").with_tenant_id("tenant-1");
    let constraints = rules().constraints().clone();
    let duplicate = vec![
        AiAppliedRuleLayer {
            scope: scope.clone(),
            row_version: 1,
        },
        AiAppliedRuleLayer {
            scope: scope.clone(),
            row_version: 2,
        },
    ];
    assert!(matches!(
        AiResolvedRuleSet::new(scope.clone(), constraints.clone(), duplicate),
        Err(AiError::InvalidConfiguration(_))
    ));

    let foreign_tenant = vec![
        AiAppliedRuleLayer {
            scope: AiScope::new("tenant", "tenant-2").with_tenant_id("tenant-2"),
            row_version: 1,
        },
        AiAppliedRuleLayer {
            scope: scope.clone(),
            row_version: 1,
        },
    ];
    assert!(matches!(
        AiResolvedRuleSet::new(scope.clone(), constraints.clone(), foreign_tenant),
        Err(AiError::InvalidConfiguration(_))
    ));

    assert!(matches!(
        AiResolvedRuleSet::new(
            scope.clone(),
            constraints,
            vec![AiAppliedRuleLayer {
                scope,
                row_version: -1,
            }],
        ),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn cumulative_rule_usage_enforces_estimate_actual_steps_and_elapsed_time() {
    let first = resolution(1_800_000_000);
    let started = AiRuleRunUsage::default()
        .validate(&first)
        .expect("zero usage should start at trusted evaluation time");
    let estimated = crate::AiBudgetAmounts {
        output_tokens: 80,
        tool_units: 1,
        image_units: 1,
        cost_microunits: 800,
        runs: 1,
        ..crate::AiBudgetAmounts::default()
    };
    assert_eq!(
        started
            .projected_provider_with_web_searches(estimated, 0, &first)
            .expect("estimate should fit")
            .provider_calls(),
        1
    );
    let actual = crate::AiBudgetAmounts {
        output_tokens: 70,
        tool_units: 1,
        cost_microunits: 700,
        runs: 1,
        ..crate::AiBudgetAmounts::default()
    };
    let accepted = started
        .accept_provider_with_web_searches(actual, 0, &resolution(1_800_000_004))
        .and_then(|usage| usage.accept_tool_calls(1, &resolution(1_800_000_005)))
        .expect("authoritative usage and one tool should fit");
    assert_eq!(accepted.steps(), 2);
    let search_accepted = started
        .accept_provider_with_web_searches(actual, 1, &resolution(1_800_000_004))
        .expect("one completed search should fit the exact run ceiling");
    assert_eq!(search_accepted.web_search_calls(), 1);
    assert!(matches!(
        started.projected_provider_with_web_searches(estimated, 2, &first),
        Err(AiError::BudgetDenied)
    ));
    assert!(matches!(
        accepted.validate(&resolution(1_800_000_011)),
        Err(AiError::BudgetDenied)
    ));
    assert!(matches!(
        started.accept_provider_with_web_searches(
            crate::AiBudgetAmounts {
                output_tokens: 101,
                runs: 1,
                ..crate::AiBudgetAmounts::default()
            },
            0,
            &first,
        ),
        Err(AiError::BudgetDenied)
    ));
}
