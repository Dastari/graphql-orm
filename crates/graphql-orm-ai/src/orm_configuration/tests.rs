//! Unit tests for budget capacity reporting and stranded-reservation reclamation.

mod fixtures;

use std::sync::Arc;

use time::Duration;

use self::fixtures::{
    AllowConfiguration, DenyConfiguration, RESERVED_INPUT_TOKENS, TENANT, admin_principal,
    audit_actions, configuration_service, expire_reservation,
    make_run_terminal_without_releasing_lease, scope, scope_input, seed_other_tenant_reservation,
    stale_mfa_principal, stranded_reservation_fixture, terminate_run, usage_entries,
};
use crate::{AiConfigurationService, AiError, AiScope, ReclaimAiBudgetReservationInput};

#[tokio::test]
async fn reclaim_uses_custody_under_a_deny_everything_host_policy() {
    let (mut database, now, reservation_id) = stranded_reservation_fixture().await;
    terminate_run(&database).await;
    expire_reservation(
        &database,
        reservation_id,
        (now - Duration::days(2)).unix_timestamp(),
    )
    .await;
    database.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
    let service = configuration_service(database, Arc::new(AllowConfiguration), now, true);
    let before = service
        .budget_scope_capacity(&admin_principal(now), scope())
        .await
        .unwrap();
    let reclaimed = service
        .reclaim_budget_reservation(
            &admin_principal(now),
            ReclaimAiBudgetReservationInput {
                scope: scope_input(),
                reservation_id,
                expected_version: before.reservations[0].row_version,
            },
        )
        .await
        .unwrap();
    assert_eq!(reclaimed.state, "committed");
}

#[tokio::test]
async fn reclaim_refuses_a_closed_recovery_epoch() {
    let (database, now, reservation_id) = stranded_reservation_fixture().await;
    terminate_run(&database).await;
    expire_reservation(
        &database,
        reservation_id,
        (now - Duration::days(2)).unix_timestamp(),
    )
    .await;
    let service = configuration_service(database.clone(), Arc::new(AllowConfiguration), now, true);
    let before = service
        .budget_scope_capacity(&admin_principal(now), scope())
        .await
        .unwrap();
    crate::orm_runtime_recovery::close_test_epoch(&database).await;
    let result = service
        .reclaim_budget_reservation(
            &admin_principal(now),
            ReclaimAiBudgetReservationInput {
                scope: scope_input(),
                reservation_id,
                expected_version: before.reservations[0].row_version,
            },
        )
        .await;
    assert!(matches!(result, Err(AiError::RuntimeNotReady)));
    let after = service
        .budget_scope_capacity(&admin_principal(now), scope())
        .await
        .unwrap();
    assert_eq!(after.reservations[0].state, before.reservations[0].state);
    assert_eq!(after.policies[0].committed_input_tokens, 0);
}

#[tokio::test]
async fn expired_uncertain_reservation_is_reclaimable_and_reported() {
    let (database, now, reservation_id) = stranded_reservation_fixture().await;
    let service = configuration_service(database.clone(), Arc::new(AllowConfiguration), now, true);
    let principal = admin_principal(now);

    let before = service
        .budget_scope_capacity(&principal, scope())
        .await
        .expect("capacity reporting should succeed");
    assert_eq!(before.policies.len(), 1);
    assert_eq!(
        before.policies[0].reserved_input_tokens,
        RESERVED_INPUT_TOKENS as i64
    );
    assert_eq!(before.policies[0].committed_input_tokens, 0);
    assert_eq!(before.uncertain_reservation_count, 1);
    assert_eq!(before.reserved_reservation_count, 0);
    assert!(!before.truncated);
    assert_eq!(before.reservations.len(), 1);
    assert!(!before.reservations[0].expired);
    assert!(!before.reservations[0].run_terminal);
    assert!(!before.reservations[0].reclaimable);

    terminate_run(&database).await;
    expire_reservation(
        &database,
        reservation_id,
        (now - Duration::days(2)).unix_timestamp(),
    )
    .await;

    let stranded = service
        .budget_scope_capacity(&principal, scope())
        .await
        .expect("capacity reporting should succeed");
    assert_eq!(stranded.expired_reservation_count, 1);
    assert_eq!(stranded.reclaimable_reservation_count, 1);
    assert!(stranded.reservations[0].reclaimable);
    let expected_version = stranded.reservations[0].row_version;

    assert!(matches!(
        service
            .reclaim_budget_reservation(
                &principal,
                ReclaimAiBudgetReservationInput {
                    scope: scope_input(),
                    reservation_id,
                    expected_version: expected_version + 5,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));

    let reclaimed = service
        .reclaim_budget_reservation(
            &principal,
            ReclaimAiBudgetReservationInput {
                scope: scope_input(),
                reservation_id,
                expected_version,
            },
        )
        .await
        .expect("an expired uncertain reservation on a terminal run reclaims");
    assert_eq!(reclaimed.state, "committed");
    assert_eq!(
        reclaimed.reserved_input_tokens,
        RESERVED_INPUT_TOKENS as i64
    );

    let after = service
        .budget_scope_capacity(&principal, scope())
        .await
        .expect("capacity reporting should succeed");
    assert_eq!(after.policies[0].reserved_input_tokens, 0);
    assert_eq!(
        after.policies[0].committed_input_tokens,
        RESERVED_INPUT_TOKENS as i64
    );
    assert_eq!(after.uncertain_reservation_count, 0);
    assert_eq!(after.reclaimable_reservation_count, 0);
    assert!(after.reservations.is_empty());

    let usage = usage_entries(&database).await;
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].budget_reservation_id, reservation_id);
    assert_eq!(usage[0].input_tokens, RESERVED_INPUT_TOKENS as i64);
    assert_eq!(usage[0].cached_input_tokens, 0);
    assert!(
        audit_actions(&database)
            .await
            .contains(&"ai.budget_reservation.reclaim".to_owned())
    );

    // Replay of the same exact-version request cannot double-count.
    assert!(matches!(
        service
            .reclaim_budget_reservation(
                &principal,
                ReclaimAiBudgetReservationInput {
                    scope: scope_input(),
                    reservation_id,
                    expected_version,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));
}

#[tokio::test]
async fn unexpired_or_active_uncertain_reservations_are_not_reclaimable() {
    let (database, now, reservation_id) = stranded_reservation_fixture().await;
    let service = configuration_service(database.clone(), Arc::new(AllowConfiguration), now, true);
    let principal = admin_principal(now);
    let version = service
        .budget_scope_capacity(&principal, scope())
        .await
        .expect("capacity reporting should succeed")
        .reservations[0]
        .row_version;

    // Expired long ago, but the owning run is still running.
    expire_reservation(
        &database,
        reservation_id,
        (now - Duration::days(2)).unix_timestamp(),
    )
    .await;
    assert!(matches!(
        service
            .reclaim_budget_reservation(
                &principal,
                ReclaimAiBudgetReservationInput {
                    scope: scope_input(),
                    reservation_id,
                    expected_version: version,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));

    // A terminal state alone is insufficient while stale lease evidence
    // remains. Reporting and mutation must agree on the same fail-closed
    // reclaimability predicate.
    make_run_terminal_without_releasing_lease(&database).await;
    let terminal_but_leased = service
        .budget_scope_capacity(&principal, scope())
        .await
        .expect("capacity reporting should succeed");
    assert!(terminal_but_leased.reservations[0].run_terminal);
    assert!(!terminal_but_leased.reservations[0].reclaimable);
    assert!(matches!(
        service
            .reclaim_budget_reservation(
                &principal,
                ReclaimAiBudgetReservationInput {
                    scope: scope_input(),
                    reservation_id,
                    expected_version: terminal_but_leased.reservations[0].row_version,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));

    // Terminal run, but the expiry grace has not elapsed.
    terminate_run(&database).await;
    expire_reservation(
        &database,
        reservation_id,
        (now - Duration::minutes(1)).unix_timestamp(),
    )
    .await;
    let capacity = service
        .budget_scope_capacity(&principal, scope())
        .await
        .expect("capacity reporting should succeed");
    assert!(capacity.reservations[0].expired);
    assert!(capacity.reservations[0].run_terminal);
    assert!(!capacity.reservations[0].reclaimable);
    assert!(matches!(
        service
            .reclaim_budget_reservation(
                &principal,
                ReclaimAiBudgetReservationInput {
                    scope: scope_input(),
                    reservation_id,
                    expected_version: capacity.reservations[0].row_version,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));

    // Nothing moved between the reserved and committed columns.
    assert_eq!(
        capacity.policies[0].reserved_input_tokens,
        RESERVED_INPUT_TOKENS as i64
    );
    assert_eq!(capacity.policies[0].committed_input_tokens, 0);
    assert!(usage_entries(&database).await.is_empty());
}

#[tokio::test]
async fn reclamation_requires_authorization_recent_mfa_and_deployment_opt_in() {
    let (database, now, reservation_id) = stranded_reservation_fixture().await;
    terminate_run(&database).await;
    expire_reservation(
        &database,
        reservation_id,
        (now - Duration::days(2)).unix_timestamp(),
    )
    .await;
    let principal = admin_principal(now);
    let input = || ReclaimAiBudgetReservationInput {
        scope: scope_input(),
        reservation_id,
        expected_version: 1,
    };

    let denied = configuration_service(database.clone(), Arc::new(DenyConfiguration), now, true);
    assert!(matches!(
        denied.reclaim_budget_reservation(&principal, input()).await,
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        denied.budget_scope_capacity(&principal, scope()).await,
        Err(AiError::Forbidden)
    ));

    let allowed = configuration_service(database.clone(), Arc::new(AllowConfiguration), now, true);
    assert!(matches!(
        allowed
            .reclaim_budget_reservation(&stale_mfa_principal(), input())
            .await,
        Err(AiError::RecentMfaRequired)
    ));

    let unconfigured =
        configuration_service(database.clone(), Arc::new(AllowConfiguration), now, false);
    assert!(matches!(
        unconfigured
            .reclaim_budget_reservation(&principal, input())
            .await,
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(
        !unconfigured
            .budget_scope_capacity(&principal, scope())
            .await
            .expect("capacity reporting works without the reclamation opt-in")
            .reservations[0]
            .reclaimable
    );

    // No refused path may move capacity or append usage.
    assert!(usage_entries(&database).await.is_empty());
}

#[tokio::test]
async fn capacity_reporting_filters_the_exact_tenant_before_its_bound() {
    let (database, now, reservation_id) = stranded_reservation_fixture().await;
    let _other_reservation = seed_other_tenant_reservation(&database).await;
    let service = configuration_service(database, Arc::new(AllowConfiguration), now, true);

    let capacity = service
        .budget_scope_capacity(&admin_principal(now), scope())
        .await
        .expect("exact-tenant capacity reporting should succeed");

    assert_eq!(capacity.reservations.len(), 1);
    assert_eq!(capacity.reservations[0].id, reservation_id);
    assert!(!capacity.truncated);
}

#[tokio::test]
async fn reclamation_rejects_a_cross_scope_counter_link() {
    let (database, now, _reservation_id) = stranded_reservation_fixture().await;
    let other_reservation_id = seed_other_tenant_reservation(&database).await;
    terminate_run(&database).await;
    expire_reservation(
        &database,
        other_reservation_id,
        (now - Duration::days(2)).unix_timestamp(),
    )
    .await;
    let service = configuration_service(database.clone(), Arc::new(AllowConfiguration), now, true);
    let other_scope = AiScope::new("tenant", TENANT).with_tenant_id("other-tenant");
    let candidate = service
        .budget_scope_capacity(&admin_principal(now), other_scope.clone())
        .await
        .expect("the malformed reservation remains observable")
        .reservations
        .into_iter()
        .next()
        .expect("the other-tenant reservation should be visible");
    assert!(candidate.reclaimable);

    assert!(matches!(
        service
            .reclaim_budget_reservation(
                &admin_principal(now),
                ReclaimAiBudgetReservationInput {
                    scope: crate::AiScopeInput {
                        kind: other_scope.kind,
                        id: other_scope.id,
                        tenant_id: other_scope.tenant_id,
                    },
                    reservation_id: other_reservation_id,
                    expected_version: candidate.row_version,
                },
            )
            .await,
        Err(AiError::PersistenceFailed)
    ));
    assert!(usage_entries(&database).await.is_empty());
    let original_capacity = service
        .budget_scope_capacity(&admin_principal(now), scope())
        .await
        .expect("the original scope capacity remains readable");
    assert_eq!(
        original_capacity.policies[0].reserved_input_tokens,
        RESERVED_INPUT_TOKENS as i64
    );
    assert_eq!(original_capacity.policies[0].committed_input_tokens, 0);
}
