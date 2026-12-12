use std::sync::Arc;

use agql_auth::FixedClock;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::prelude::SqliteBackend;

use super::anchor::{
    AiRuntimeEpochAnchor, AiRuntimeEpochAnchorStore, anchor_generation, new_anchor_generation,
};
use super::service::OrmAiRuntimeRecoveryService;
use super::tests_support::{
    database, epoch_row, file_database, now, reconcile, seed_approval, seed_run, services,
};
use crate::persistence::AiApprovalRecord;
use crate::runtime::ai_schema_module_fingerprint;
use crate::{AiError, AiRuntimeStartGate};

/// Host anchor storage outside the database, with a switch that fails
/// the write after a readiness transaction commits and a gate that
/// pauses one finalizing write.
#[derive(Default)]
struct MemoryAnchor {
    value: std::sync::Mutex<Option<AiRuntimeEpochAnchor>>,
    rotation: Arc<tokio::sync::Mutex<()>>,
    fail_committed_write: std::sync::atomic::AtomicBool,
    pause_final_write: std::sync::Mutex<Option<FinalWriteGate>>,
    lease_requests: std::sync::atomic::AtomicUsize,
}

/// Holds the next finalizing write (one that clears the pending
/// generation), which an open makes after its database commit.
struct FinalWriteGate {
    reached: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl FinalWriteGate {
    fn install(
        anchor: &MemoryAnchor,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (reached, reached_signal) = tokio::sync::oneshot::channel();
        let (release_signal, release) = tokio::sync::oneshot::channel();
        *anchor.pause_final_write.lock().expect("gate") = Some(Self { reached, release });
        (reached_signal, release_signal)
    }
}

impl MemoryAnchor {
    fn held(&self) -> AiRuntimeEpochAnchor {
        self.value
            .lock()
            .expect("anchor")
            .clone()
            .expect("an anchor should be stored")
    }
}

#[async_trait]
impl AiRuntimeEpochAnchorStore for MemoryAnchor {
    async fn load(&self) -> Result<Option<AiRuntimeEpochAnchor>, AiError> {
        Ok(self.value.lock().expect("anchor").clone())
    }

    async fn lock_rotation(&self) -> Result<Box<dyn Send>, AiError> {
        self.lease_requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Box::new(self.rotation.clone().lock_owned().await))
    }

    async fn compare_exchange(
        &self,
        expected: Option<&AiRuntimeEpochAnchor>,
        anchor: &AiRuntimeEpochAnchor,
    ) -> Result<bool, AiError> {
        // Force scheduling at both the stage and finalize CAS boundaries.
        // Concurrent openers must hold the rotation lease across this yield.
        tokio::task::yield_now().await;
        if anchor.pending_generation().is_none() {
            let gate = self.pause_final_write.lock().expect("gate").take();
            if let Some(gate) = gate {
                let _ = gate.reached.send(());
                let _ = gate.release.await;
            }
        }
        if anchor.pending_generation().is_none()
            && self
                .fail_committed_write
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(AiError::PersistenceFailed);
        }
        let mut value = self.value.lock().expect("anchor");
        if value.as_ref() != expected {
            return Ok(false);
        }
        *value = Some(anchor.clone());
        Ok(true)
    }
}

fn anchored(
    database: &Database<SqliteBackend>,
    anchor: &Arc<MemoryAnchor>,
) -> OrmAiRuntimeRecoveryService {
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(FixedClock::new(now())))
        .with_epoch_anchor(anchor.clone())
}

#[tokio::test]
async fn a_file_level_restore_of_an_anchored_store_starts_closed() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let live_path = directory.path().join("live.sqlite");
    let image_path = directory.path().join("image.sqlite");
    let anchor = Arc::new(MemoryAnchor::default());

    let live = file_database(&live_path, true).await;
    let recovery = anchored(&live, &anchor);
    let first = recovery.readiness_proof().await.expect("first open");
    let approval_id = seed_approval(&live).await;

    // A file-level backup: a copy of the database file, taken while no
    // write is in flight, with the live epoch and its deployment-local
    // marker inside it.
    let sidecar = |path: &std::path::Path, suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    std::fs::copy(&live_path, &image_path).expect("database image");
    for suffix in ["-wal", "-shm"] {
        if sidecar(&live_path, suffix).exists() {
            std::fs::copy(sidecar(&live_path, suffix), sidecar(&image_path, suffix))
                .expect("database image sidecar");
        }
    }

    // The deployment keeps running: an ordinary restart reopens the same
    // epoch and moves the anchor on.
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("ordinary restart")
            .epoch_id(),
        first.epoch_id()
    );

    // The image is restored and the runtime starts against it.
    let restored = file_database(&image_path, false).await;
    // Without the anchor the restored store is an ordinary restart: the
    // live epoch came back with the rows.
    assert_eq!(
        OrmAiRuntimeRecoveryService::new(restored.clone(), Arc::new(FixedClock::new(now())))
            .readiness_proof()
            .await
            .expect("an unanchored restore reopens")
            .epoch_id(),
        first.epoch_id()
    );
    // With it, the store starts closed and no operator step was needed
    // to keep it closed.
    let restored_recovery = anchored(&restored, &anchor);
    let gate = AiRuntimeStartGate::new(ai_schema_module_fingerprint().expect("fingerprint"));
    assert!(matches!(
        restored_recovery.open_start_gate(&gate).await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(!gate.is_ready());
    // The refusal changed nothing in the restored store.
    assert_eq!(
        AiApprovalRecord::find_by_id(&restored, &approval_id)
            .await
            .expect("approval")
            .expect("restored approval")
            .state,
        "approved"
    );

    // The operator reconciles and acknowledges; that closes the restored
    // work and re-establishes the anchor.
    let applied = reconcile(&restored_recovery).await;
    assert_eq!(applied.closure().approvals_expired(), 1);
    let acknowledged = restored_recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "restore-operator", "reviewed")
        .await
        .expect("acknowledged restore");
    assert_ne!(acknowledged.epoch_id(), first.epoch_id());
    assert_eq!(
        restored_recovery
            .readiness_proof()
            .await
            .expect("the acknowledged store reopens")
            .epoch_id(),
        acknowledged.epoch_id()
    );
    // The anchor now belongs to the restored store only.
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[tokio::test]
async fn cancellation_after_restaging_preserves_a_previously_committed_pending_value() {
    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    let recovery = anchored(&database, &anchor);
    recovery.readiness_proof().await.unwrap();
    anchor
        .fail_committed_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(recovery.readiness_proof().await.is_err());
    anchor
        .fail_committed_write
        .store(false, std::sync::atomic::Ordering::SeqCst);
    recovery.stage_anchor().await.unwrap(); // cancellation before DB work
    recovery
        .readiness_proof()
        .await
        .expect("committed generation remains held");
}

#[tokio::test]
async fn a_stale_finalizer_cannot_overwrite_a_winning_anchor() {
    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    let recovery = anchored(&database, &anchor);
    let rotation = recovery.stage_anchor().await.unwrap().unwrap();
    let winner = AiRuntimeEpochAnchor {
        generation: Some(new_anchor_generation()),
        pending_generation: None,
    };
    assert!(
        anchor
            .compare_exchange(Some(&rotation.staged), &winner)
            .await
            .unwrap()
    );
    assert!(matches!(
        recovery.commit_anchor(Some(rotation)).await,
        Err(AiError::Conflict)
    ));
    assert_eq!(anchor.held(), winner);
}

#[tokio::test]
async fn concurrent_rotations_leave_a_reopenable_anchor() {
    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    let first = anchored(&database, &anchor);
    first.readiness_proof().await.unwrap();
    let second = anchored(&database, &anchor);
    let (a, b) = tokio::join!(first.readiness_proof(), second.readiness_proof());
    assert_eq!(a.unwrap().epoch_id(), b.unwrap().epoch_id());
    anchored(&database, &anchor)
        .readiness_proof()
        .await
        .unwrap();
}

/// Racer A commits its generation to the database and is then held
/// before its final anchor write while racer B attempts a full rotation.
/// Without an exclusive lease B completes, A's late write replaces B's
/// anchor with a generation the database no longer carries, and every
/// later open refuses. With the lease B waits for A, so the anchor ends
/// on B's generation and the store reopens.
#[tokio::test]
async fn a_rotation_held_after_commit_cannot_strand_a_later_rotation() {
    use std::sync::atomic::Ordering::SeqCst;

    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    let epoch = anchored(&database, &anchor)
        .readiness_proof()
        .await
        .expect("first open")
        .epoch_id();

    let (reached, release) = FinalWriteGate::install(&anchor);
    let racer_a = tokio::spawn({
        let recovery = anchored(&database, &anchor);
        async move { recovery.readiness_proof().await }
    });
    reached
        .await
        .expect("racer A commits and reaches its final anchor write");
    let committed_by_a = anchor_generation(&epoch_row(&database, epoch).await)
        .map(str::to_owned)
        .expect("racer A's generation is in the database");
    assert_eq!(
        anchor.held().pending_generation(),
        Some(committed_by_a.as_str())
    );

    let leases_before_b = anchor.lease_requests.load(SeqCst);
    let racer_b = tokio::spawn({
        let recovery = anchored(&database, &anchor);
        async move { recovery.readiness_proof().await }
    });
    // Let B run until it either finishes a whole rotation or waits on
    // the lease racer A still holds.
    let b_rotated_while_a_was_held = loop {
        if racer_b.is_finished() {
            break true;
        }
        if anchor.lease_requests.load(SeqCst) > leases_before_b
            && anchor.rotation.try_lock().is_err()
        {
            break false;
        }
        tokio::task::yield_now().await;
    };

    release.send(()).expect("racer A is still held");
    let a = racer_a.await.expect("racer A task");
    let b = racer_b.await.expect("racer B task");
    assert!(
        matches!(a, Ok(_) | Err(AiError::Conflict)),
        "racer A either finishes or refuses cleanly: {a:?}"
    );
    assert_eq!(b.expect("racer B rotates").epoch_id(), epoch);

    let recorded = anchor_generation(&epoch_row(&database, epoch).await).map(str::to_owned);
    assert_ne!(recorded.as_deref(), Some(committed_by_a.as_str()));
    assert_eq!(
        anchor.held().generation(),
        recorded.as_deref(),
        "the anchor must hold racer B's generation \
         (B rotated while A was held: {b_rotated_while_a_was_held})"
    );
    assert_eq!(
        anchored(&database, &anchor)
            .readiness_proof()
            .await
            .expect("a fresh open succeeds after both rotations")
            .epoch_id(),
        epoch
    );
}

#[tokio::test]
async fn an_ordinary_restart_rotates_the_anchor_and_keeps_the_epoch() {
    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    let recovery = anchored(&database, &anchor);

    let first = recovery.readiness_proof().await.expect("first open");
    let first_anchor = anchor.held();
    assert!(first_anchor.generation().is_some());
    assert_eq!(first_anchor.pending_generation(), None);

    let second = recovery.readiness_proof().await.expect("restart");
    let second_anchor = anchor.held();
    // Leases are bound to the epoch, so a restart must not replace it.
    assert_eq!(second.epoch_id(), first.epoch_id());
    assert_ne!(second_anchor.generation(), first_anchor.generation());
    assert_eq!(second_anchor.pending_generation(), None);
    assert_eq!(
        anchor_generation(&epoch_row(&database, first.epoch_id()).await),
        second_anchor.generation()
    );
}

#[tokio::test]
async fn a_failed_anchor_write_after_commit_does_not_close_the_store() {
    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    let recovery = anchored(&database, &anchor);
    let first = recovery.readiness_proof().await.expect("first open");

    anchor
        .fail_committed_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::PersistenceFailed)
    ));
    // The store now carries the staged generation, which the host still
    // holds as pending.
    let staged = anchor.held();
    assert_eq!(
        anchor_generation(&epoch_row(&database, first.epoch_id()).await),
        staged.pending_generation()
    );

    anchor
        .fail_committed_write
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("the next start reopens")
            .epoch_id(),
        first.epoch_id()
    );
}

#[tokio::test]
async fn a_lost_anchor_or_another_store_starts_closed() {
    let database = database().await;
    let anchor = Arc::new(MemoryAnchor::default());
    anchored(&database, &anchor)
        .readiness_proof()
        .await
        .expect("first open");

    // The store is anchored and the host presents nothing.
    assert!(matches!(
        anchored(&database, &Arc::new(MemoryAnchor::default()))
            .readiness_proof()
            .await,
        Err(AiError::RuntimeNotReady)
    ));
    // The host holds a generation and the store has an empty ledger.
    let other = super::tests_support::database().await;
    assert!(matches!(
        anchored(&other, &anchor).readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    // Neither refusal disturbed the anchored store.
    anchored(&database, &anchor)
        .readiness_proof()
        .await
        .expect("the anchored store still opens");
}

#[tokio::test]
async fn enabling_the_anchor_adopts_a_live_epoch_and_acknowledgements_anchor_theirs() {
    let database = database().await;
    let (unanchored, _, _) = services(&database);
    let first = unanchored.readiness_proof().await.expect("first epoch");
    assert_eq!(
        anchor_generation(&epoch_row(&database, first.epoch_id()).await),
        None
    );

    let anchor = Arc::new(MemoryAnchor::default());
    let recovery = anchored(&database, &anchor);
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("the anchor adopts the live epoch")
            .epoch_id(),
        first.epoch_id()
    );
    assert_eq!(
        anchor_generation(&epoch_row(&database, first.epoch_id()).await),
        anchor.held().generation()
    );

    // An existing store upgraded in place records its first epoch
    // already anchored.
    let upgraded = super::tests_support::database().await;
    seed_run(&upgraded, "queued").await;
    let upgraded_anchor = Arc::new(MemoryAnchor::default());
    let upgraded_recovery = anchored(&upgraded, &upgraded_anchor);
    assert!(matches!(
        upgraded_recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    let proof = upgraded_recovery
        .acknowledge_in_place_upgrade("upgrade-operator", "upgraded in place")
        .await
        .expect("acknowledged upgrade");
    assert_eq!(
        anchor_generation(&epoch_row(&upgraded, proof.epoch_id()).await),
        upgraded_anchor.held().generation()
    );
    assert_eq!(
        upgraded_recovery
            .readiness_proof()
            .await
            .expect("the upgraded store reopens")
            .epoch_id(),
        proof.epoch_id()
    );
}
