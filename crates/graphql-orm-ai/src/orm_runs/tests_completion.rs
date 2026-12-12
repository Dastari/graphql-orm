//! Retained-response, terminal-completion, and retry-scheduling tests.

use agql_auth::Clock;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::Duration;

use super::checkpoint_parity::{Fixture, attempt_outcomes, fixture, run_record, seed_queued};
use super::events::TERMINAL_EVENT_METADATA_FORMAT_V2;
use super::tests_support::{inbox_events, session_events};
use super::{AiRunCompletion, canonical_second, open_terminal_event_metadata, retry_transaction};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSessionRecord, AiSessionRecordWhereInput, AiStoredProviderResponseRecord,
    UpdateAiSessionRecordInput,
};
use crate::{AiError, AiRunState};

#[tokio::test]
async fn a_returned_retained_response_is_recorded_even_after_the_lease_is_lost() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-retained")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let ledger = || async {
        fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiStoredProviderResponseRecord>()
                        .limit(4)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("ledger should load")
    };
    // A provider that did not store the response records nothing.
    let unstored = crate::AiProviderCallResult::test_result(&lease, None, "resp_kept", vec![]);
    fixture
        .service
        .record_retained_provider_response(&lease, &unstored)
        .await
        .expect("nothing to record");
    assert!(ledger().await.is_empty());

    // The lease expires and is recovered before the coordinator records.
    fixture.clock.advance_seconds(61);
    fixture.service.recover_expired_leases().await.unwrap();
    let stored = unstored.with_test_provider_retains_responses(true);
    fixture
        .service
        .record_retained_provider_response(&lease, &stored)
        .await
        .expect("recording needs no live lease");
    // Idempotent.
    fixture
        .service
        .record_retained_provider_response(&lease, &stored)
        .await
        .unwrap();
    let rows = ledger().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, lease.session_id().0);
    assert_eq!(rows[0].provider_response_id, "resp_kept");
    assert_eq!(rows[0].cleanup_state, "retained");
}

async fn stored_response_rows(fixture: &Fixture) -> Vec<AiStoredProviderResponseRecord> {
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiStoredProviderResponseRecord>()
                    .limit(8)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("ledger should load")
}

#[tokio::test]
async fn a_retained_response_is_never_filed_under_another_run() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    seed_queued(&fixture).await;
    let first = fixture
        .service
        .claim_next("worker-a")
        .await
        .unwrap()
        .unwrap();
    let second = fixture
        .service
        .claim_next("worker-b")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.session_id(), second.session_id());
    let result = crate::AiProviderCallResult::test_result(&first, None, "resp_first", vec![])
        .with_test_provider_retains_responses(true);
    assert!(matches!(
        fixture
            .service
            .record_retained_provider_response(&second, &result)
            .await,
        Err(AiError::InvalidInput(_))
    ));
    assert!(stored_response_rows(&fixture).await.is_empty());
    fixture
        .service
        .record_retained_provider_response(&first, &result)
        .await
        .expect("the matching run records");
    let rows = stored_response_rows(&fixture).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, first.session_id().0);
}

#[tokio::test]
async fn a_response_returned_after_session_deletion_is_due_at_once() {
    for state in ["deleting", "deleted"] {
        let fixture = fixture().await;
        seed_queued(&fixture).await;
        let lease = fixture
            .service
            .claim_next("worker-late")
            .await
            .unwrap()
            .unwrap();
        let session = AiSessionRecord::find_by_id(&fixture.database, &lease.session_id().0)
            .await
            .unwrap()
            .unwrap();
        AiSessionRecord::update_by_id(
            &fixture.database,
            &session.id,
            UpdateAiSessionRecordInput {
                state: Some(state.to_owned()),
                deleted_at: Some(Some(fixture.clock.now().unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let result = crate::AiProviderCallResult::test_result(&lease, None, "resp_late", vec![])
            .with_test_provider_retains_responses(true);
        fixture
            .service
            .record_retained_provider_response(&lease, &result)
            .await
            .expect("a late response still records");
        let rows = stored_response_rows(&fixture).await;
        assert_eq!(rows.len(), 1, "{state}");
        if state == "deleted" {
            // Retention releases only rows of deleting sessions, so a
            // finalized session's row is due at once instead of staying
            // retained forever.
            assert_eq!(rows[0].cleanup_state, "delete_required");
            assert_eq!(
                rows[0].cleanup_next_attempt_at,
                Some(fixture.clock.now().unix_timestamp())
            );
        } else {
            // A deleting session keeps its purge cutoff: retention
            // releases the row then, and finalization waits for it.
            assert_eq!(rows[0].cleanup_state, "retained");
        }
    }
}

#[tokio::test]
async fn a_retry_after_a_lost_commit_acknowledgement_does_not_repeat_the_transition() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-lost-ack")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    let completion = AiRunCompletion::new(
        AiRunState::Failed,
        "provider_failed",
        Some("provider_failed".to_owned()),
        None,
    )
    .expect("completion should validate");
    let now = canonical_second(fixture.clock.now());
    let mut attempts = 0;
    let result = retry_transaction(2, || {
        attempts += 1;
        let first = attempts == 1;
        let attempt = fixture
            .service
            .finish_once(lease.clone(), completion.clone(), now);
        async move {
            let outcome = attempt.await;
            if first {
                // The first attempt committed, but its acknowledgement
                // was lost and surfaced as a retryable failure.
                outcome?;
                return Err(TransactionError::Retryable(OrmPublicError::new(
                    OrmErrorCode::ServiceUnavailable,
                )));
            }
            outcome
        }
    })
    .await;
    assert_eq!(attempts, 2, "the lost acknowledgement must be retried");
    assert!(
        matches!(result.map_err(map_transaction), Err(AiError::Conflict)),
        "the retried transition must be refused by its fence"
    );
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Failed.as_str()
    );
    assert_eq!(attempt_outcomes(&fixture).await.len(), 1);
    assert_eq!(session_events(&fixture).await.len(), 1);
    assert_eq!(inbox_events(&fixture).await.len(), 1);
}

#[tokio::test]
async fn terminal_completion_is_fenced_and_records_one_immutable_outcome() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let leased = fixture
        .service
        .claim_next("worker-complete")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let running = fixture
        .service
        .start(&leased)
        .await
        .expect("run should start");
    let completion = AiRunCompletion::new(
        AiRunState::Completed,
        "provider_completed",
        None,
        Some("response-safe-reference".to_owned()),
    )
    .expect("completion should validate");
    fixture
        .service
        .finish(&running, completion)
        .await
        .expect("current fence should finish");

    let record = run_record(&fixture, run_id).await;
    assert_eq!(record.state, AiRunState::Completed.as_str());
    assert!(record.lease_owner.is_none());
    let outcomes = attempt_outcomes(&fixture).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].attempt_id, running.attempt_id());
    assert_eq!(outcomes[0].final_state, AiRunState::Completed.as_str());
    assert_eq!(
        outcomes[0].provider_response_id.as_deref(),
        Some("response-safe-reference")
    );
    let events = session_events(&fixture).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "run_completed");
    assert_eq!(events[0].run_id, Some(run_id.0));
    assert_eq!(events[0].sequence, 1);
    assert_eq!(
        open_terminal_event_metadata(&events[0].event_type, &events[0].protected_payload)
            .expect("terminal metadata should validate")
            .expect("terminal event should use metadata-only envelope"),
        serde_json::json!({
            "format": TERMINAL_EVENT_METADATA_FORMAT_V2,
            "state": "completed",
            "failure": serde_json::Value::Null,
        })
    );
    let inbox = inbox_events(&fixture).await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].event_type, "run_completed");
    assert_eq!(inbox[0].session_id, Some(running.session_id().0));
    assert!(matches!(
        fixture
            .service
            .finish(
                &running,
                AiRunCompletion::new(AiRunState::Failed, "late_failure", None, None)
                    .expect("failure should validate")
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert_eq!(session_events(&fixture).await.len(), 1);
    assert_eq!(inbox_events(&fixture).await.len(), 1);
    assert_eq!(attempt_outcomes(&fixture).await.len(), 1);
}

#[tokio::test]
async fn failed_and_recovery_completions_publish_exact_canonical_events() {
    for (state, event_type, code) in [
        (AiRunState::Failed, "run_failed", "provider_failed"),
        (
            AiRunState::RecoveryRequired,
            "run_recovery_required",
            "provider_ambiguous",
        ),
    ] {
        let fixture = fixture().await;
        let run_id = seed_queued(&fixture).await;
        let lease = fixture
            .service
            .claim_next("worker-terminal-event")
            .await
            .expect("claim should succeed")
            .expect("run should be eligible");
        let lease = fixture
            .service
            .start(&lease)
            .await
            .expect("run should start");
        fixture
            .service
            .finish(
                &lease,
                AiRunCompletion::new(state, code, Some(code.to_owned()), None)
                    .expect("terminal completion should validate"),
            )
            .await
            .expect("terminal completion should commit");

        assert_eq!(run_record(&fixture, run_id).await.state, state.as_str());
        let events = session_events(&fixture).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, event_type);
        assert_eq!(events[0].run_id, Some(run_id.0));
        let inbox = inbox_events(&fixture).await;
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].event_type, event_type);
        assert_eq!(attempt_outcomes(&fixture).await.len(), 1);
    }
}

#[tokio::test]
async fn terminal_event_failure_rolls_back_run_outcome_and_watermarks() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-terminal-rollback")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    let session = AiSessionRecord::find_by_id(&fixture.database, &lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let outcome = tx
                    .compare_and_swap::<AiSessionRecord>(
                        &session.id,
                        session.row_version,
                        AiSessionRecordWhereInput::default(),
                        UpdateAiSessionRecordInput {
                            stream_head: Some(i64::MAX),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("test should inject a terminal-event sequence overflow");

    assert!(matches!(
        fixture
            .service
            .finish(
                &lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "terminal_event_failure",
                    Some("terminal_event_failure".to_owned()),
                    None,
                )
                .expect("completion should validate"),
            )
            .await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Running.as_str()
    );
    assert!(attempt_outcomes(&fixture).await.is_empty());
    assert!(session_events(&fixture).await.is_empty());
    assert!(inbox_events(&fixture).await.is_empty());
}

#[tokio::test]
async fn scheduled_retry_relinquishes_fence_and_uses_a_new_generation() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let running = fixture
        .service
        .claim_next("worker-retry")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let running = fixture
        .service
        .start(&running)
        .await
        .expect("run should start");
    fixture
        .service
        .schedule_retry(&running, Duration::seconds(30), "provider_unavailable")
        .await
        .expect("bounded retry should schedule");
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    assert!(
        fixture
            .service
            .claim_next("worker-too-early")
            .await
            .expect("early claim should query")
            .is_none()
    );
    fixture.clock.advance_seconds(30);
    let retry = fixture
        .service
        .claim_next("worker-retry-next")
        .await
        .expect("retry claim should succeed")
        .expect("retry should now be eligible");
    assert_eq!(retry.run_id(), run_id);
    assert_eq!(retry.retry_count(), 1);
    assert_eq!(retry.lease_generation(), 2);
}
