//! Which waiters one bounded claim scan sees.
use super::super::support::waiter_exact_state;
use super::*;
use crate::persistence::UpdateAiSubscriptionWaiterRecordInput;
use graphql_orm::graphql::orm::{OrmBackend, SqlValue, WriteBackend};

/// 2040-12-25, past the last second a signed 32-bit timestamp can hold.
const AFTER_2038: i64 = 2_240_000_000;

fn single_candidate_limits() -> AiSubscriptionWaitLimits {
    AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        1,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("single-candidate limits")
}

async fn update_waiter(
    fixture: &WaitFixture,
    waiter_id: Uuid,
    input: UpdateAiSubscriptionWaiterRecordInput,
) {
    let updated = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let waiter = tx
                    .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                    &waiter.id,
                    waiter.row_version,
                    waiter_exact_state(&waiter.state),
                    input,
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("waiter update should commit");
    assert!(matches!(updated, ConditionalUpdateOutcome::Updated(_)));
}

async fn set_updated_at(fixture: &WaitFixture, waiter_id: Uuid, updated_at: i64) {
    let [updated_at_bind, id_bind] = [1, 2].map(AiOrmBackend::placeholder);
    AiOrmBackend::execute_with_binds(
        fixture.database.pool(),
        &format!(
            "UPDATE graphql_orm_ai_subscription_waiters SET updated_at = {updated_at_bind} \
             WHERE id = {id_bind}"
        ),
        &[SqlValue::Int(updated_at), SqlValue::Uuid(waiter_id)],
    )
    .await
    .expect("updated_at should change");
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_timed_out_waiter_is_claimed_ahead_of_healthy_waiters_after_2038() {
    let fixture = wait_fixture_with_limits(single_candidate_limits()).await;
    let mut waiters = Vec::new();
    for _ in 0..4 {
        waiters.push(fixture.register().await.waiter_id().0);
    }
    let overdue = waiters.pop().expect("one overdue waiter");
    for (index, waiter_id) in waiters.iter().enumerate() {
        update_waiter(
            &fixture,
            *waiter_id,
            UpdateAiSubscriptionWaiterRecordInput {
                expires_at: Some(AFTER_2038 + 3_600),
                ..Default::default()
            },
        )
        .await;
        set_updated_at(&fixture, *waiter_id, index as i64).await;
    }
    fixture.clock.advance_seconds(AFTER_2038 - TEST_NOW);
    let claim = fixture
        .service
        .claim_next("after-2038-worker")
        .await
        .expect("the scan should succeed")
        .expect("a waiter should be claimed");
    assert_eq!(claim.waiter_id().0, overdue);
    assert_eq!(claim.claim_generation, 1);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_live_claim_never_hides_an_expired_claim_after_2038() {
    let fixture = wait_fixture_with_limits(single_candidate_limits()).await;
    let live = fixture.register().await.waiter_id().0;
    let lapsed = fixture.register().await.waiter_id().0;
    for (waiter_id, claim_expires_at, updated_at) in
        [(live, AFTER_2038 + 60, 1), (lapsed, AFTER_2038 - 60, 2)]
    {
        update_waiter(
            &fixture,
            waiter_id,
            UpdateAiSubscriptionWaiterRecordInput {
                state: Some("claimed".to_owned()),
                claim_owner: Some(Some("earlier-worker".to_owned())),
                claim_generation: Some(1),
                claim_expires_at: Some(Some(claim_expires_at)),
                ..Default::default()
            },
        )
        .await;
        set_updated_at(&fixture, waiter_id, updated_at).await;
    }
    fixture.clock.advance_seconds(AFTER_2038 - TEST_NOW);
    let claim = fixture
        .service
        .claim_next("after-2038-worker")
        .await
        .expect("the scan should succeed")
        .expect("the lapsed claim should be taken over");
    assert_eq!(claim.waiter_id().0, lapsed);
    assert_eq!(claim.claim_generation, 2, "a takeover advances the fence");
    assert!(
        fixture
            .service
            .claim_next("second-worker")
            .await
            .expect("the scan should succeed")
            .is_none(),
        "live claims are never taken over"
    );
}

/// One waiter's scan-relevant columns, as offsets from now.
#[derive(Clone, Copy, Debug)]
struct Waiter {
    state: &'static str,
    claim_expires_in: Option<i64>,
    expires_in: i64,
}

const fn waiting(claim_failed_ago: Option<i64>, expires_in: i64) -> Waiter {
    Waiter {
        state: "waiting",
        claim_expires_in: match claim_failed_ago {
            Some(seconds) => Some(-seconds),
            None => None,
        },
        expires_in,
    }
}

const fn claimed(claim_expires_in: Option<i64>) -> Waiter {
    Waiter {
        state: "claimed",
        claim_expires_in,
        expires_in: 3_600,
    }
}

/// Each target is behind three peers that were updated earlier, so only the
/// scan for its own class can load it into a window of one.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_every_eligible_class_reaches_a_window_of_one() {
    let fixture = wait_fixture_with_limits(single_candidate_limits()).await;
    let mut waiters = Vec::new();
    for _ in 0..4 {
        waiters.push(fixture.register().await.waiter_id().0);
    }
    let (target_id, peer_ids) = waiters.split_first().expect("registered waiters");
    for (case, target, peer) in [
        ("timing out now", waiting(None, 0), waiting(None, 3_600)),
        (
            "failed and timed out",
            waiting(Some(60), -30),
            waiting(Some(600), 3_600),
        ),
        (
            "failed and timing out now",
            waiting(Some(60), 0),
            waiting(Some(600), 3_600),
        ),
        ("lease lapsing now", claimed(Some(0)), claimed(Some(60))),
        ("lease missing", claimed(None), claimed(Some(60))),
    ] {
        for (position, (waiter_id, waiter)) in peer_ids
            .iter()
            .map(|peer_id| (peer_id, peer))
            .chain([(target_id, target)])
            .enumerate()
        {
            update_waiter(
                &fixture,
                *waiter_id,
                UpdateAiSubscriptionWaiterRecordInput {
                    state: Some(waiter.state.to_owned()),
                    claim_expires_at: Some(waiter.claim_expires_in.map(|offset| TEST_NOW + offset)),
                    expires_at: Some(TEST_NOW + waiter.expires_in),
                    ..Default::default()
                },
            )
            .await;
            set_updated_at(&fixture, *waiter_id, position as i64).await;
        }
        let candidates = fixture
            .service
            .load_claim_candidates(
                OffsetDateTime::from_unix_timestamp(TEST_NOW).expect("test time"),
            )
            .await
            .expect("candidates should load");
        assert_eq!(
            candidates
                .iter()
                .map(|waiter| waiter.id)
                .collect::<Vec<_>>(),
            [*target_id],
            "{case}"
        );
    }
}
