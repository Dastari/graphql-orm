//! Parks whose wait cannot be read never hide the ones behind them.

use agql_auth::Clock;
use graphql_orm::graphql::orm::{OrmBackend, SqlValue, WriteBackend};
use time::Duration;
use uuid::Uuid;

use super::record::AiProviderSessionBindingRecord;
use super::service::OrmAiProviderSessionService;
use super::tests_support::{
    ParkFixture, confirmed_park, parked_wait_fixture, persist_approval_wait_graph,
    service_with_limits,
};
use crate::hidden_rows_test_policy::HiddenRows;
use crate::{AiOrmBackend, AiProviderSessionLimits, AiProviderSessionService};

const WINDOW: usize = 2;
const UNREADABLE: usize = 4 * WINDOW + 1;

fn small_limits() -> AiProviderSessionLimits {
    let limits = AiProviderSessionLimits::default();
    AiProviderSessionLimits::new(
        limits.idle_ttl(),
        limits.absolute_lifetime(),
        limits.claim_lease_ttl(),
        limits.cleanup_lease_ttl(),
        limits.maximum_retry_delay(),
        limits.maximum_retries(),
        WINDOW,
    )
    .expect("small cleanup limits should validate")
}

async fn binding(fixture: &ParkFixture, id: Uuid) -> AiProviderSessionBindingRecord {
    AiProviderSessionBindingRecord::find_by_id(&fixture.database, &id)
        .await
        .expect("binding lookup should succeed")
        .expect("binding should exist")
}

/// Sets the place of a binding in the scan order.
async fn set_updated_at(fixture: &ParkFixture, id: Uuid, updated_at: i64) {
    AiOrmBackend::execute_with_binds(
        fixture.database.pool(),
        &format!(
            "UPDATE graphql_orm_ai_provider_session_bindings SET updated_at = {} WHERE id = {}",
            AiOrmBackend::placeholder(1),
            AiOrmBackend::placeholder(2)
        ),
        &[SqlValue::Int(updated_at), SqlValue::Uuid(id)],
    )
    .await
    .expect("update time should change");
}

async fn insert_park(
    fixture: &ParkFixture,
    template: &AiProviderSessionBindingRecord,
    run_id: Uuid,
    confirmed: bool,
    updated_at: i64,
) -> Uuid {
    let now = fixture.clock.now().unix_timestamp();
    let id = Uuid::new_v4();
    let mut park = confirmed_park(template, id, &fixture.lease, now + 600);
    park.claimed_run_id = Some(run_id);
    if !confirmed {
        park.parked_checkpoint_id = None;
        park.parked_checkpoint_fingerprint = None;
        park.parked_confirmed_at = None;
        park.parked_expires_at = None;
        park.claim_owner = Some("lapsed-worker".to_owned());
        park.claim_expires_at = Some(now - 1);
    }
    AiProviderSessionBindingRecord::insert(&fixture.database, park)
        .await
        .expect("park should insert");
    set_updated_at(fixture, id, updated_at).await;
    id
}

/// Claims within `maximum_calls` bounded scans.
async fn claim_within(service: &OrmAiProviderSessionService, maximum_calls: usize) -> Option<Uuid> {
    for _ in 0..maximum_calls {
        if let Some(claim) = service
            .claim_cleanup("small-window-cleaner")
            .await
            .expect("a park that cannot be read should not fail the scan")
        {
            return Some(claim.binding_id());
        }
    }
    None
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_unreadable_parks_never_hide_the_ones_behind_them() {
    let fixture = parked_wait_fixture().await;
    let rows = HiddenRows::default();
    let cleaner = || service_with_limits(&fixture, rows.guard(&fixture.database), small_limits());
    // The fixture's own park has a live wait whose confirmation was lost.
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .expect("exact provider session should park");
    persist_approval_wait_graph(&fixture, &parked).await;
    fixture.clock.advance_seconds(6 * 60);
    let live = fixture.binding_id;
    let template = binding(&fixture, live).await;
    let base = fixture.clock.now().unix_timestamp() - 10_000;

    // Lapsed parks whose run is not found fill more than one window.
    let mut unreadable = Vec::new();
    for index in 0..UNREADABLE {
        let gone = Uuid::new_v4();
        unreadable.push(insert_park(&fixture, &template, gone, false, base + index as i64).await);
    }
    set_updated_at(&fixture, live, base + 100).await;
    // Behind them: a lapsed park of a run that never reached its wait, and a
    // confirmed park whose run closed before closing moved it to cleanup.
    let running = insert_run(&fixture, "running").await;
    let lapsed = insert_park(&fixture, &template, running, false, base + 101).await;
    let closed_run = insert_run(&fixture, "cancelled").await;
    let closed = insert_park(&fixture, &template, closed_run, true, base + 102).await;

    // One bounded pass over all parks reaches each of them.
    let pass = (UNREADABLE + 3).div_ceil(WINDOW) + 1;
    let worker = cleaner();
    let first = claim_within(&worker, pass).await;
    assert_eq!(first, Some(lapsed));
    assert!(
        binding(&fixture, live).await.parked_confirmed_at.is_some(),
        "the live wait should be confirmed on the way"
    );
    // A restarted worker starts over and still gets there.
    let restarted = cleaner();
    assert_eq!(claim_within(&restarted, pass).await, Some(closed));
    assert_eq!(claim_within(&worker, 2 * pass).await, None);
    assert_eq!(claim_within(&restarted, 2 * pass).await, None);

    // Nothing was deleted on a guess, and the live wait is still parked.
    for id in unreadable.iter().chain([&live]) {
        let kept = binding(&fixture, *id).await;
        assert_eq!(kept.state, "parked_wait");
        assert_eq!(kept.cleanup_generation, 0);
    }

    // Without a row policy SQLite and PostgreSQL know that the runs are gone.
    if !cfg!(feature = "_mssql") {
        let unfiltered = service_with_limits(&fixture, fixture.database.clone(), small_limits());
        assert_eq!(claim_within(&unfiltered, 1).await, Some(unreadable[0]));
    }
    // In any case they end at the binding's own expiry.
    fixture
        .clock
        .advance_seconds((small_limits().absolute_lifetime() + Duration::hours(1)).whole_seconds());
    assert!(claim_within(&worker, 1).await.is_some());
}

/// Another run of the fixture's session.
async fn insert_run(fixture: &ParkFixture, state: &str) -> Uuid {
    let run =
        crate::persistence::AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist");
    let id = Uuid::new_v4();
    crate::persistence::AiRunRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiRunRecordInput {
            recovery_epoch_id: None,
            execution_selection: None,
            id,
            session_id: run.session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: run.principal_reference,
            state: state.to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 1,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("run should insert");
    id
}
