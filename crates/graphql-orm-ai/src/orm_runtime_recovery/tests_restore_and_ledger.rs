use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::fencing::{gate_admits_lease, is_epoch_not_live, require_gate_epoch};
use super::ledger::{EPOCH_STATE_LIVE, EPOCH_STATE_RESTORE_CLOSED};
use super::tests_support::{
    database, ledger_row, now, reconcile, run, seed_consent, seed_run, services,
};
use super::types::AiRuntimeClosureCounts;
use crate::persistence::{
    AiEgressConsentRecord, AiRuntimeRecoveryRecord, CreateAiRuntimeRecoveryRecordInput,
};
use crate::runtime::ai_schema_module_fingerprint;
use crate::{
    AI_SCHEMA_MODULE_VERSION, AiError, AiRestoreCollectorLimits, OrmAiRestoreFactCollector,
};

#[tokio::test]
async fn an_empty_ledger_on_existing_state_requires_reconcile_and_acknowledgement() {
    let database = database().await;
    let (recovery, runs, gate) = services(&database);
    // Leased rows without an expiry, as a stripped or pre-epoch snapshot
    // could carry them.
    let first = seed_run(&database, "running").await;
    let second = seed_run(&database, "leased").await;
    let consent = seed_consent(&database).await;
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        runs.claim_next("recovery-worker").await,
        Err(AiError::RuntimeNotReady)
    ));

    let small = AiRestoreCollectorLimits::new(1, 1, 1).expect("small limits");
    assert!(matches!(
        recovery
            .clone()
            .with_limits(small)
            .reconcile_restore(
                &OrmAiRestoreFactCollector::new(recovery.database.clone()),
                ai_schema_module_fingerprint().expect("fingerprint"),
                None,
            )
            .await,
        Err(AiError::InvalidConfiguration(_))
    ));
    assert_eq!(run(&database, first).await.state, "running");

    let applied = reconcile(&recovery).await;
    assert_eq!(applied.closure().runs_recovery_required(), 2);
    assert_eq!(applied.closure().egress_consents_revoked(), 1);
    for id in [first, second] {
        assert_eq!(run(&database, id).await.state, "recovery_required");
    }
    let revoked = AiEgressConsentRecord::find_by_id(&database, &consent)
        .await
        .expect("lookup")
        .expect("consent");
    assert!(revoked.revoked_at.is_some());
    let proof = recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "restore-operator", "reviewed")
        .await
        .expect("the reviewed closure should be acknowledged");
    gate.open(&proof)
        .expect("the acknowledged epoch opens the gate");
}

#[tokio::test]
async fn reconcile_restore_closes_every_run_and_repeats_as_a_no_op() {
    let database = database().await;
    let (recovery, runs, gate) = services(&database);
    recovery.open_start_gate(&gate).await.expect("first epoch");
    let queued = seed_run(&database, "queued").await;
    let leased = seed_run(&database, "queued").await;
    let lease = runs
        .claim_next("recovery-worker")
        .await
        .expect("claim")
        .expect("one run should lease");
    let (queued, leased) = if lease.run_id().0 == leased {
        (queued, leased)
    } else {
        (leased, queued)
    };
    let consent = seed_consent(&database).await;
    let leased_generation = run(&database, leased).await.lease_generation;

    // A file-level restore would carry the deployment-local marker; the
    // operator runs closure explicitly and the store closes.
    let applied = reconcile(&recovery).await;
    assert!(!applied.is_repeat());
    assert_ne!(Some(applied.epoch_id()), gate.epoch_id());
    assert_eq!(applied.closure().runs_recovery_required(), 2);
    assert_eq!(applied.closure().egress_consents_revoked(), 1);

    for id in [queued, leased] {
        let closed = run(&database, id).await;
        assert_eq!(closed.state, "recovery_required");
        assert!(closed.attempt_id.is_none() && closed.lease_owner.is_none());
        assert!(closed.recovery_epoch_id.is_none());
    }
    assert_eq!(
        run(&database, leased).await.lease_generation,
        leased_generation + 1
    );
    let revoked = AiEgressConsentRecord::find_by_id(&database, &consent)
        .await
        .expect("lookup")
        .expect("consent");
    assert_eq!(revoked.revoked_at, Some(now().unix_timestamp()));

    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        runs.claim_next("recovery-worker").await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        runs.heartbeat(&lease).await,
        Err(AiError::RuntimeNotReady)
    ));

    let repeated = reconcile(&recovery).await;
    assert!(repeated.is_repeat());
    assert_eq!(repeated.epoch_id(), applied.epoch_id());
    assert_eq!(repeated.closure(), AiRuntimeClosureCounts::default());
    assert_eq!(run(&database, queued).await.state, "recovery_required");
}

#[tokio::test]
async fn acknowledged_restore_reopens_only_after_local_closure() {
    let database = database().await;
    let (recovery, runs, gate) = services(&database);
    let first = recovery.readiness_proof().await.expect("first epoch");

    // Acknowledgement needs a current, locally recorded restore closure.
    assert!(matches!(
        recovery
            .acknowledge_reviewed_restore(first.epoch_id(), "operator", "reviewed")
            .await,
        Err(AiError::Conflict)
    ));
    let closed_run = seed_run(&database, "queued").await;
    let applied = reconcile(&recovery).await;
    assert!(matches!(
        recovery
            .acknowledge_reviewed_restore(Uuid::new_v4(), "operator", "reviewed")
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        recovery
            .acknowledge_reviewed_restore(applied.epoch_id(), "operator", " ")
            .await,
        Err(AiError::InvalidInput(_))
    ));

    let proof = recovery
        .acknowledge_reviewed_restore(
            applied.epoch_id(),
            "restore-operator",
            "reviewed closed runs after restore",
        )
        .await
        .expect("a reviewed local closure should be acknowledged");
    gate.open(&proof)
        .expect("the acknowledged epoch opens the gate");
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("the acknowledged epoch is live")
            .epoch_id(),
        proof.epoch_id()
    );
    let acknowledged = AiRuntimeRecoveryRecord::find_by_id(&database, &proof.epoch_id())
        .await
        .expect("lookup")
        .expect("acknowledged epoch");
    assert_eq!(
        acknowledged.operator_subject.as_deref(),
        Some("restore-operator")
    );
    assert_eq!(
        acknowledged.action_counts["reason"],
        "reviewed closed runs after restore"
    );
    assert_eq!(
        acknowledged.action_counts["reconciledEpochId"],
        serde_json::json!(applied.epoch_id())
    );

    // Closed runs stay closed; only new work is claimable.
    assert_eq!(run(&database, closed_run).await.state, "recovery_required");
    let fresh = seed_run(&database, "queued").await;
    let lease = runs
        .claim_next("recovery-worker")
        .await
        .expect("claim")
        .expect("new work should be claimable");
    assert_eq!(lease.run_id().0, fresh);
    assert!(gate_admits_lease(&gate, &lease));
}

#[tokio::test]
async fn a_restored_closure_row_cannot_be_acknowledged() {
    let database = database().await;
    let (recovery, _, _) = services(&database);
    let restored = Uuid::new_v4();
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.insert::<AiRuntimeRecoveryRecord>(CreateAiRuntimeRecoveryRecordInput {
                    id: restored,
                    epoch_sequence: 1,
                    module_version: AI_SCHEMA_MODULE_VERSION.to_owned(),
                    module_fingerprint: ai_schema_module_fingerprint().expect("fingerprint"),
                    state: EPOCH_STATE_RESTORE_CLOSED.to_owned(),
                    start_gate_open: false,
                    recorded_locally_at: None,
                    fatal_issue_count: 1,
                    warning_count: 0,
                    action_counts: serde_json::json!({}),
                    operator_subject: None,
                    completed_at: Some(1_800_000_000),
                })
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("restored ledger row should insert");
    assert!(matches!(
        recovery
            .acknowledge_reviewed_restore(restored, "operator", "reviewed")
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[tokio::test]
async fn a_proof_from_another_store_does_not_admit_its_leases() {
    let store = database().await;
    let other = database().await;
    let (recovery, runs, gate) = services(&store);
    let (other_recovery, _, _) = services(&other);
    recovery.readiness_proof().await.expect("store epoch");
    other_recovery
        .open_start_gate(&gate)
        .await
        .expect("the other store's proof opens the gate");
    seed_run(&store, "queued").await;
    let lease = runs
        .claim_next("recovery-worker")
        .await
        .expect("claim")
        .expect("store run should lease");
    assert!(gate.is_ready());
    assert!(!gate_admits_lease(&gate, &lease));

    let gate_epoch = gate.epoch_id();
    let refused = store
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move { require_gate_epoch(tx, gate_epoch).await })
        })
        .await;
    assert!(matches!(refused, Err(error) if is_epoch_not_live(error.public_error())));
}

#[tokio::test]
async fn out_of_range_sequences_never_open_close_or_acknowledge() {
    let fingerprint = ai_schema_module_fingerprint().expect("fingerprint");
    for sequence in [0, -7, i64::MAX] {
        for state in [EPOCH_STATE_LIVE, EPOCH_STATE_RESTORE_CLOSED] {
            let database = database().await;
            let (recovery, runs, _) = services(&database);
            let row = ledger_row(&database, sequence, state, fingerprint.clone()).await;
            let queued = seed_run(&database, "queued").await;
            assert!(
                matches!(
                    recovery.readiness_proof().await,
                    Err(AiError::RuntimeNotReady)
                ),
                "sequence {sequence} {state} must not yield a proof"
            );
            assert!(matches!(
                runs.claim_next("range-worker").await,
                Err(AiError::RuntimeNotReady)
            ));
            assert!(
                matches!(
                    recovery
                        .reconcile_restore(
                            &OrmAiRestoreFactCollector::new(recovery.database.clone()),
                            fingerprint.clone(),
                            None,
                        )
                        .await,
                    Err(AiError::PersistenceFailed)
                ),
                "sequence {sequence} {state} must not record a closure"
            );
            assert_eq!(run(&database, queued).await.state, "queued");
            assert!(matches!(
                recovery
                    .acknowledge_reviewed_restore(row, "operator", "reviewed")
                    .await,
                Err(AiError::Conflict)
            ));
            assert!(matches!(
                recovery
                    .acknowledge_in_place_upgrade("operator", "upgraded in place")
                    .await,
                Err(AiError::Conflict)
            ));
        }
    }
}

#[tokio::test]
async fn the_last_recordable_sequence_refuses_any_successor() {
    let fingerprint = ai_schema_module_fingerprint().expect("fingerprint");
    let last = i64::MAX - 1;

    // A live epoch at the last position stays usable but takes no
    // successor: neither a module upgrade nor a restore closure.
    let store = database().await;
    let (recovery, _, _) = services(&store);
    let live = ledger_row(&store, last, EPOCH_STATE_LIVE, fingerprint.clone()).await;
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("a valid live epoch yields a proof")
            .epoch_id(),
        live
    );
    let queued = seed_run(&store, "queued").await;
    assert!(matches!(
        recovery
            .reconcile_restore(
                &OrmAiRestoreFactCollector::new(recovery.database.clone()),
                fingerprint.clone(),
                None,
            )
            .await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(run(&store, queued).await.state, "queued");

    let upgraded = database().await;
    let (recovery, _, _) = services(&upgraded);
    ledger_row(
        &upgraded,
        last,
        EPOCH_STATE_LIVE,
        "previous-module".to_owned(),
    )
    .await;
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::PersistenceFailed)
    ));

    let closed = database().await;
    let (recovery, _, _) = services(&closed);
    let closure = ledger_row(
        &closed,
        last,
        EPOCH_STATE_RESTORE_CLOSED,
        fingerprint.clone(),
    )
    .await;
    assert!(matches!(
        recovery
            .acknowledge_reviewed_restore(closure, "operator", "reviewed")
            .await,
        Err(AiError::PersistenceFailed)
    ));
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
}
