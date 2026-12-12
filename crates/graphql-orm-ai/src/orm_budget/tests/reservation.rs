//! Unit tests for atomic budget reservation admission, policy enforcement, and fencing.

use time::Duration;

use super::support::{
    SUBJECT, TENANT, counter_count, fixture, only_counter, request, resolved_principal,
    seed_running_run,
};
use crate::persistence::{AiBudgetPolicyRecord, CreateAiBudgetPolicyRecordInput};
use crate::{AiBudgetAmounts, AiBudgetService, AiError, AiScope};

#[tokio::test]
async fn concurrent_reservations_cannot_overspend_one_counter() {
    let fixture = fixture(100).await;
    let first = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let second = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let first_request = request(first.0, first.1, first.2, 60, "concurrent-1", fixture.now);
    let second_request = request(
        second.0,
        second.1,
        second.2,
        60,
        "concurrent-2",
        fixture.now,
    );

    let (first_result, second_result) = tokio::join!(
        fixture.service.reserve(&fixture.principal, first_request),
        fixture.service.reserve(&fixture.principal, second_request),
    );
    let successful = usize::from(first_result.is_ok()) + usize::from(second_result.is_ok());
    let denied = usize::from(matches!(first_result, Err(AiError::BudgetDenied)))
        + usize::from(matches!(second_result, Err(AiError::BudgetDenied)));
    assert_eq!(successful, 1, "exactly one reservation should fit");
    assert_eq!(denied, 1, "the racing overspend should be denied");

    let counter = only_counter(&fixture.database).await;
    assert_eq!(counter.reserved_input_tokens, 60);
    assert_eq!(counter.reserved_runs, 1);
    assert_eq!(counter.committed_input_tokens, 0);
}

#[tokio::test]
async fn provisioned_deployment_policies_coexist_with_interactive_policies() {
    let fixture = fixture(100).await;
    let provisioner = crate::OrmAiBudgetPolicyProvisioner::new(
        fixture.database.clone(),
        crate::AiDeploymentActor::new("config-file").unwrap(),
        crate::AiBudgetPolicyManagementLimits::new(
            AiBudgetAmounts {
                input_tokens: 1_000,
                output_tokens: 1_000,
                tool_units: 100,
                image_units: 100,
                cost_microunits: 10_000,
                runs: 100,
            },
            10,
        )
        .unwrap(),
    );
    let outcome = provisioner
        .ensure_budget_policy(crate::AiDeploymentBudgetPolicy {
            scope: AiScope::new("tenant", TENANT),
            principal_kind: None,
            principal_subject: None,
            interval: crate::AiBudgetIntervalInput::Day,
            maximum_input_tokens: Some(40),
            maximum_output_tokens: Some(1_000),
            maximum_tool_units: None,
            maximum_image_units: None,
            maximum_cost_microunits: None,
            maximum_runs: Some(100),
            enabled: true,
        })
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        crate::AiDeploymentBudgetPolicyOutcome::Created(_)
    ));
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    // The interactive policy allows 100 input tokens; the stricter
    // deployment policy also applies and denies 60 without a partial write.
    assert!(matches!(
        fixture
            .service
            .reserve(
                &fixture.principal,
                request(run.0, run.1, run.2, 60, "deployment-deny", fixture.now),
            )
            .await,
        Err(AiError::BudgetDenied)
    ));
    assert_eq!(counter_count(&fixture.database).await, 0);
    fixture
        .service
        .reserve(
            &fixture.principal,
            request(run.0, run.1, run.2, 30, "deployment-fit", fixture.now),
        )
        .await
        .expect("a reservation within both policies should be admitted");
    assert_eq!(counter_count(&fixture.database).await, 2);
}

#[tokio::test]
async fn every_applicable_policy_is_checked_before_any_counter_is_written() {
    let fixture = fixture(100).await;
    AiBudgetPolicyRecord::insert(
        &fixture.database,
        CreateAiBudgetPolicyRecordInput {
            id: uuid::Uuid::new_v4(),
            provisioned_by: None,
            scope_key: crate::ai_scope_key(&AiScope::new("tenant", TENANT).with_tenant_id(TENANT)),
            scope_kind: "tenant".to_owned(),
            scope_id: TENANT.to_owned(),
            tenant_id: Some(TENANT.to_owned()),
            principal_kind: Some("user".to_owned()),
            principal_subject: Some(SUBJECT.to_owned()),
            interval_kind: "day".to_owned(),
            maximum_input_tokens: Some(50),
            maximum_output_tokens: Some(1_000),
            maximum_tool_units: Some(100),
            maximum_image_units: Some(100),
            maximum_cost_microunits: Some(10_000),
            maximum_runs: Some(100),
            enabled: true,
        },
    )
    .await
    .expect("principal policy should seed");
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;

    assert!(matches!(
        fixture
            .service
            .reserve(
                &fixture.principal,
                request(run.0, run.1, run.2, 60, "multi-policy", fixture.now),
            )
            .await,
        Err(AiError::BudgetDenied)
    ));
    assert_eq!(
        counter_count(&fixture.database).await,
        0,
        "a denied later policy must not leave a partial counter reservation"
    );
}

#[tokio::test]
async fn reservation_requires_fresh_principal_tenant_binding_and_current_fence() {
    let fixture = fixture(100).await;
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let valid = request(run.0, run.1, run.2, 20, "security", fixture.now);
    let stale = resolved_principal(fixture.now - Duration::minutes(1));
    assert!(matches!(
        fixture.service.reserve(&stale, valid.clone()).await,
        Err(AiError::ReauthorizationFailed)
    ));

    let mut wrong_tenant = valid.clone();
    wrong_tenant.scope.tenant_id = Some("different-tenant".to_owned());
    assert!(matches!(
        fixture
            .service
            .reserve(&fixture.principal, wrong_tenant)
            .await,
        Err(AiError::Forbidden)
    ));

    let mut swapped_scope = valid.clone();
    swapped_scope.scope.id = "different-scope".to_owned();
    assert!(matches!(
        fixture
            .service
            .reserve(&fixture.principal, swapped_scope)
            .await,
        Err(AiError::Forbidden)
    ));

    let mut stale_fence = valid;
    stale_fence.lease_generation = 2;
    assert!(matches!(
        fixture
            .service
            .reserve(&fixture.principal, stale_fence)
            .await,
        Err(AiError::Conflict)
    ));
    assert_eq!(counter_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn reservation_refuses_a_closed_epoch_before_any_counter_is_written() {
    let fixture = fixture(100).await;
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let valid = request(run.0, run.1, run.2, 20, "closed-epoch", fixture.now);
    crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
    assert!(matches!(
        fixture.service.reserve(&fixture.principal, valid).await,
        Err(AiError::RuntimeNotReady)
    ));
    assert_eq!(counter_count(&fixture.database).await, 0);
}

#[tokio::test]
async fn reservation_refuses_a_lease_from_an_earlier_live_epoch() {
    let fixture = fixture(100).await;
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let valid = request(run.0, run.1, run.2, 20, "successor-epoch", fixture.now);
    // A live successor epoch (as after a module upgrade) sits above the
    // epoch the run's lease was granted under.
    crate::orm_runtime_recovery::advance_test_epoch(&fixture.database).await;
    assert!(matches!(
        fixture.service.reserve(&fixture.principal, valid).await,
        Err(AiError::Conflict)
    ));
    assert_eq!(counter_count(&fixture.database).await, 0);
}
